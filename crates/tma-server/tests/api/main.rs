//! End-to-end API tests: the real server and worker against Postgres, Redis and
//! an S3 bucket, driven through the same client the apps use.
//!
//! They need every `TMA_TEST_*` variable of [`harness::Services`]; without them
//! each test skips itself, or fails when `TMA_TEST_REQUIRED` is set, as in CI.
//! Every test has its own server, database and bucket, so they run side by side.
#![expect(clippy::unwrap_used, clippy::expect_used, reason = "tests fail loudly on purpose")]

mod accounts;
mod auth;
mod command_line;
mod documents;
mod files;
mod harness;
mod housekeeping;
mod limits;
mod mfa;
mod misuse;
mod office;
mod settings;
mod shares;
mod workflow;
mod zz_routes;
