//! The BTD 700's vendor HID reports: which codec and rate its radio link is
//! really using. Read-only; nothing here changes a setting.
//!
//! The protocol is not published by Sennheiser. It was worked out by the
//! authors of hatemosphere/hdb630-control-macos (MIT) and sobalap/btd700ctl,
//! and checked by them on dongle firmware 3.11.0.

pub const VENDOR_ID: u16 = 0x3542;
pub const PRODUCT_ID: u16 = 0x3001;
pub const USAGE_PAGE: u16 = 0xFFA2;
pub const USAGE: u16 = 0x0001;
