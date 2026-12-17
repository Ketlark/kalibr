//! Single integration-test binary for `kalibr-core`: one process, so libtest runs every
//! scenario of every module in parallel instead of one binary after another.

mod common;

mod check;
mod finish;
#[cfg(unix)]
mod finish_catch_up;
mod gate;
mod git_timeout;
mod invariants;
mod metrics;
mod review;
mod review_families;
mod work_items;
