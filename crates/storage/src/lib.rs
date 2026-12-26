//! Where Silicon Apps keeps things: records in Postgres, files in S3.
//!
//! The server and `move-data` both use this, so they always agree on the tables
//! and on the names of the files.

pub mod database;
pub mod files;
