//! The BTD 700 over USB HID, read through IOKit.
//!
//! The device is opened without seizing it, so Sennheiser's own app keeps
//! working beside this one. Everything runs on one thread that sleeps until
//! the dongle has something to say.

use std::cell::{Cell, RefCell, UnsafeCell};
use std::ffi::{CStr, c_void};
use std::ptr::{self, NonNull};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread::{self, JoinHandle};

use block2::RcBlock;
use lyre_engine::DeviceError;
use objc2_core_foundation::{
    CFDictionary, CFIndex, CFNumber, CFRetained, CFRunLoop, CFRunLoopRunResult, CFString,
    kCFRunLoopDefaultMode,
};
use objc2_io_kit::{
    IOHIDDevice, IOHIDManager, IOHIDReportType, IOReturn, kIOHIDDeviceUsageKey,
    kIOHIDDeviceUsagePageKey, kIOHIDOptionsTypeNone, kIOHIDProductIDKey, kIOHIDVendorIDKey,
    kIOReturnSuccess,
};

use crate::dongle::{
    DongleStatus, Exchange, PRODUCT_ID, Query, REPORT_ID, REPORT_LEN, USAGE, USAGE_PAGE, VENDOR_ID,
};

/// How long the dongle gets to answer one query, in seconds.
const ANSWER_TIMEOUT: f64 = 1.0;

/// What Core Foundation itself uses for "until something happens".
const FOREVER: f64 = 1.0e10;

/// Watches for the dongle and follows its status until dropped.
pub struct DongleMonitor {
    stopping: Arc<AtomicBool>,
    run_loop: Option<RunLoop>,
    thread: Option<JoinHandle<()>>,
}

/// The watching thread's run loop, held by whoever wants to stop it.
struct RunLoop(CFRetained<CFRunLoop>);

// SAFETY: Apple documents Core Foundation's run loop calls as safe from any
// thread, and `stop` below uses no others.
unsafe impl Send for RunLoop {}
// SAFETY: as above.
unsafe impl Sync for RunLoop {}

impl DongleMonitor {
    /// Calls `on_change` with each new status, and with None when the dongle
    /// is unplugged. Without a dongle, or without permission to read it, it is
    /// never called.
    ///
    /// The callback runs on the watching thread and must not drop the monitor,
    /// which waits for that thread to end.
    pub fn start(
        on_change: impl Fn(Option<DongleStatus>) + Send + 'static,
    ) -> Result<Self, DeviceError> {
        let stopping = Arc::new(AtomicBool::new(false));
        let (ready, started) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("btd700".into())
            .spawn({
                let stopping = Arc::clone(&stopping);
                move || {
                    let Some(run_loop) = CFRunLoop::current() else {
                        return;
                    };
                    let _ = ready.send(RunLoop(run_loop.clone()));
                    watch(&run_loop, &stopping, Box::new(on_change));
                }
            })
            .map_err(|error| DeviceError::Other(error.to_string()))?;
        Ok(Self {
            stopping,
            run_loop: started.recv().ok(),
            thread: Some(thread),
        })
    }
}

impl Drop for DongleMonitor {
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::Release);
        if let Some(RunLoop(run_loop)) = &self.run_loop {
            // A plain stop is lost if the loop isn't running at that moment. A
            // block waits in the loop until it is.
            let stop = RcBlock::new(|| {
                if let Some(run_loop) = CFRunLoop::current() {
                    run_loop.stop();
                }
            });
            // SAFETY: the mode is one of Core Foundation's own, and the block
            // captures nothing, so it may run on the loop's thread.
            unsafe {
                run_loop.perform_block(kCFRunLoopDefaultMode.map(AsRef::as_ref), Some(&stop))
            };
            run_loop.wake_up();
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Everything the callbacks need. They all run on the thread that owns it, one
/// at a time, and no borrow is held while calling out.
struct Watcher {
    exchange: RefCell<Exchange>,
    dongle: RefCell<Option<CFRetained<IOHIDDevice>>>,
    /// Told that a dongle is there, so told when it leaves as well.
    announced: Cell<bool>,
    /// IOKit writes each report here before calling back.
    report: UnsafeCell<[u8; REPORT_LEN]>,
    on_change: Box<dyn Fn(Option<DongleStatus>)>,
}

fn watch(
    run_loop: &CFRunLoop,
    stopping: &AtomicBool,
    on_change: Box<dyn Fn(Option<DongleStatus>)>,
) {
    let watcher = Watcher {
        exchange: RefCell::new(Exchange::default()),
        dongle: RefCell::new(None),
        announced: Cell::new(false),
        report: UnsafeCell::new([0; REPORT_LEN]),
        on_change,
    };
    let context = watcher.context();
    // SAFETY: Core Foundation defines this constant.
    let Some(mode) = (unsafe { kCFRunLoopDefaultMode }) else {
        return;
    };
    let manager = IOHIDManager::new(None, kIOHIDOptionsTypeNone);
    // SAFETY: the dictionary holds the keys and number values that matching
    // expects. The callbacks get `watcher`, which outlives them: they only run
    // inside this thread's run loop, and that isn't entered again after the
    // loop below.
    unsafe {
        manager.set_device_matching(Some(matching().as_opaque()));
        manager.register_device_matching_callback(Some(plugged_in), context);
        manager.register_device_removal_callback(Some(unplugged), context);
        manager.schedule_with_run_loop(run_loop, mode);
    }
    // Opens the dongle now or whenever it appears. Whether that worked shows
    // when the device itself is opened.
    manager.open(kIOHIDOptionsTypeNone);

    while !stopping.load(Ordering::Acquire) {
        let waiting = watcher.exchange.borrow().is_waiting();
        let limit = if waiting { ANSWER_TIMEOUT } else { FOREVER };
        match CFRunLoop::run_in_mode(Some(mode), limit, true) {
            CFRunLoopRunResult::TimedOut if waiting => {
                let next = watcher.exchange.borrow_mut().give_up();
                watcher.go_on(next);
            }
            // The loop has nothing to listen to and would return at once,
            // forever.
            CFRunLoopRunResult::Finished => break,
            _ => {}
        }
    }

    watcher.let_go();
    // SAFETY: the same loop and mode as above, on the loop's own thread.
    unsafe { manager.unschedule_from_run_loop(run_loop, mode) };
    manager.close(kIOHIDOptionsTypeNone);
}

/// Matches the dongle's vendor interface only, not the one with its media keys.
fn matching() -> CFRetained<CFDictionary<CFString, CFNumber>> {
    let key = |key: &CStr| CFString::from_str(&key.to_string_lossy());
    let number = |value: u16| CFNumber::new_i32(value.into());
    CFDictionary::from_slices(
        &[
            &key(kIOHIDVendorIDKey),
            &key(kIOHIDProductIDKey),
            &key(kIOHIDDeviceUsagePageKey),
            &key(kIOHIDDeviceUsageKey),
        ],
        &[
            &number(VENDOR_ID),
            &number(PRODUCT_ID),
            &number(USAGE_PAGE),
            &number(USAGE),
        ],
    )
}

impl Watcher {
    fn context(&self) -> *mut c_void {
        ptr::from_ref(self).cast_mut().cast()
    }

    fn take(&self, device: CFRetained<IOHIDDevice>) {
        if self.dongle.borrow().is_some() || !device.conforms_to(USAGE_PAGE.into(), USAGE.into()) {
            return;
        }
        let opened = device.open(kIOHIDOptionsTypeNone);
        if opened != kIOReturnSuccess {
            tracing::debug!(status = opened, "the dongle can't be read");
            return;
        }
        let report = NonNull::from(&self.report).cast::<u8>();
        // SAFETY: `report` has room for the stated length. It and the context
        // live in this `Watcher`, which unregisters the callback before it goes.
        unsafe {
            device.register_input_report_callback(
                report,
                REPORT_LEN as CFIndex,
                Some(report_arrived),
                self.context(),
            );
        }
        *self.dongle.borrow_mut() = Some(device);
        let first = self.exchange.borrow_mut().begin();
        self.go_on(first);
    }

    fn let_go(&self) {
        let Some(device) = self.dongle.borrow_mut().take() else {
            return;
        };
        let report = NonNull::from(&self.report).cast::<u8>();
        // SAFETY: passing no callback ends the registration made in `take`.
        unsafe {
            device.register_input_report_callback(
                report,
                REPORT_LEN as CFIndex,
                None,
                ptr::null_mut(),
            );
        }
        device.close(kIOHIDOptionsTypeNone);
        *self.exchange.borrow_mut() = Exchange::default();
    }

    fn holds(&self, device: NonNull<IOHIDDevice>) -> bool {
        let dongle = self.dongle.borrow();
        dongle
            .as_ref()
            .is_some_and(|held| CFRetained::as_ptr(held) == device)
    }

    /// Sends the next query, if there is one, and passes on what is new.
    fn go_on(&self, mut next: Option<Query>) {
        while let Some(query) = next {
            if self.send(query) {
                break;
            }
            next = self.exchange.borrow_mut().give_up();
        }
        let news = self.exchange.borrow_mut().news();
        if let Some(status) = news {
            self.announced.set(true);
            (self.on_change)(Some(status));
        }
    }

    fn send(&self, query: Query) -> bool {
        let Some(device) = self.dongle.borrow().clone() else {
            return false;
        };
        let mut report = query.encode();
        // SAFETY: `report` is readable for the stated length, and the call
        // returns only once it has been sent.
        let status = unsafe {
            device.set_report(
                IOHIDReportType::Output,
                REPORT_ID.into(),
                NonNull::from(&mut report).cast(),
                REPORT_LEN as CFIndex,
            )
        };
        status == kIOReturnSuccess
    }
}

unsafe extern "C-unwind" fn plugged_in(
    context: *mut c_void,
    _result: IOReturn,
    _sender: *mut c_void,
    device: NonNull<IOHIDDevice>,
) {
    // SAFETY: `context` is the `Watcher` given at registration, still alive.
    let watcher = unsafe { &*context.cast::<Watcher>() };
    // SAFETY: IOKit passes a valid device.
    watcher.take(unsafe { CFRetained::retain(device) });
}

unsafe extern "C-unwind" fn unplugged(
    context: *mut c_void,
    _result: IOReturn,
    _sender: *mut c_void,
    device: NonNull<IOHIDDevice>,
) {
    // SAFETY: `context` is the `Watcher` given at registration, still alive.
    let watcher = unsafe { &*context.cast::<Watcher>() };
    if watcher.holds(device) {
        watcher.let_go();
        if watcher.announced.take() {
            (watcher.on_change)(None);
        }
    }
}

unsafe extern "C-unwind" fn report_arrived(
    context: *mut c_void,
    result: IOReturn,
    _sender: *mut c_void,
    _kind: IOHIDReportType,
    _id: u32,
    report: NonNull<u8>,
    length: CFIndex,
) {
    if result != kIOReturnSuccess {
        return;
    }
    // SAFETY: `context` is the `Watcher` given at registration, still alive.
    let watcher = unsafe { &*context.cast::<Watcher>() };
    let length = usize::try_from(length).unwrap_or(0).min(REPORT_LEN);
    let mut copy = [0; REPORT_LEN];
    // SAFETY: IOKit passes a buffer with `length` bytes of report in it.
    unsafe { ptr::copy_nonoverlapping(report.as_ptr(), copy.as_mut_ptr(), length) };
    let next = watcher.exchange.borrow_mut().receive(&copy[..length]);
    watcher.go_on(next);
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    /// Without a dongle this checks that watching starts and ends cleanly. With
    /// one it also prints what the dongle says.
    #[test]
    fn starts_and_stops_with_or_without_a_dongle() {
        let (sender, statuses) = mpsc::channel();
        let monitor = DongleMonitor::start(move |status| {
            let _ = sender.send(status);
        })
        .expect("a thread can be started");
        match statuses.recv_timeout(Duration::from_secs(4)) {
            Ok(status) => eprintln!("the dongle says {status:?}"),
            Err(_) => eprintln!("no dongle here, so its answers are not checked"),
        }
        let start = Instant::now();
        drop(monitor);
        assert!(start.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn stops_even_before_it_is_under_way() {
        for _ in 0..50 {
            drop(DongleMonitor::start(|_| {}).expect("a thread can be started"));
        }
    }
}
