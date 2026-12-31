//! Tests of the messages, of the client with a server that is made for them, and of the server with the client.

#![allow(clippy::unwrap_used)] // A panic is how a test fails.

mod client;
mod message;
mod round_trip;
mod screen;
mod server;
mod video;
