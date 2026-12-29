//! What happens to samples between the decoder and the device, and the
//! decision of whether anything happens at all.
//!
//! Pure: no threads, no I/O, no allocation in any `process` call.

pub mod dither;
pub mod eq;
pub mod gain;
pub mod plan;

pub use plan::{
    DeviceFormat, Fidelity, OutputMode, OutputPlan, PlanError, PlanRequest, SourceFormat, plan,
};
