//! Realtek RTD16xx family (RTD1619/RTD1619B — XpressReal T3).
//!
//! The SoC has no public TRM, so these drivers are written against
//! Realtek's own vendor kernel and device tree. Each module records which
//! file it was derived from.

pub mod thermal;
