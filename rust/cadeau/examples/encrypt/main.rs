//! Encrypts a WebM file, changes its key, or decrypts it. `player.html` plays the result in a browser.
//!
//! The keys of this example are in the arguments, which other programs of the same computer can see. A real application should not
//! do this.

#![allow(unused_crate_dependencies)]
#![allow(clippy::print_stdout)]

use std::env;
use std::error::Error;

use cadeau::xmf::encryption::{webm_change_key, EncryptionKey};
use cadeau::xmf::webm::WebmReader;

const USAGE: &str = "--in <PATH> --out <PATH> [--old-key <KEY>] [--key <KEY> --key-id <TEXT>] [--lib-xmf <PATH>]

A key has 32 hexadecimal digits. Without --key, the output is not encrypted.";

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = env::args().skip(1).collect();
    let value = |name: &str| {
        let position = args.iter().position(|arg| arg == name)?;
        args.get(position + 1).map(String::as_str)
    };
    let (Some(input), Some(output)) = (value("--in"), value("--out")) else {
        println!("Usage: {USAGE}");
        return Ok(());
    };

    // SAFETY: No initialisation or termination routine in the XMF library we should worry about for preconditions.
    #[cfg(feature = "dlopen")]
    unsafe {
        cadeau::xmf::init(value("--lib-xmf").unwrap_or("xmf"))?;
    }

    let old_key = value("--old-key").map(parse_key).transpose()?;
    let new_key = match value("--key") {
        Some(key) => {
            let id = value("--key-id").ok_or("the new key needs an ID")?;
            Some(EncryptionKey::new(parse_key(key)?, id))
        }
        None => None,
    };
    webm_change_key(input, output, old_key.as_ref(), new_key.as_ref())?;

    // Reads the copy again, as an application that has the key does.
    let mut reader = WebmReader::open(output)?;
    if let Some(key) = &new_key {
        reader.add_key(key)?;
    }
    let mut count = 0;
    while reader.next_frame()?.is_some() {
        count += 1;
    }
    println!("{count} frames");
    Ok(())
}

fn parse_key(text: &str) -> Result<[u8; 16], Box<dyn Error>> {
    if text.len() != 32 || !text.bytes().all(|digit| digit.is_ascii_hexdigit()) {
        return Err("a key has 32 hexadecimal digits".into());
    }
    Ok(u128::from_str_radix(text, 16)?.to_be_bytes())
}
