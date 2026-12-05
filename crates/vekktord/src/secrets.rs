use std::io::{ErrorKind, Write as _};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};

use laravel::str::Ulid;
use sha2::{Digest, Sha256};

const KEY_FILE: &str = "secret-capability-key";
const KEY_BYTES: usize = 32;
const BLOCK_BYTES: usize = 64;

/// RFC 2104 over SHA-256.
pub fn hmac_sha256(key: &[u8], message: &[u8]) -> [u8; 32] {
    let mut block = [0u8; BLOCK_BYTES];
    if key.len() > BLOCK_BYTES {
        block[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let inner_pad = block.map(|byte| byte ^ 0x36);
    let outer_pad = block.map(|byte| byte ^ 0x5c);
    let inner = Sha256::new()
        .chain_update(inner_pad)
        .chain_update(message)
        .finalize();
    Sha256::new()
        .chain_update(outer_pad)
        .chain_update(inner)
        .finalize()
        .into()
}

/// The thread's MCP bearer. It stays the same across turns, so the provider session survives
/// between them.
pub fn capability(thread_id: Ulid) -> laravel::Result<String> {
    let key = key()?;
    Ok(hex::encode(hmac_sha256(
        &key,
        thread_id.to_string().as_bytes(),
    )))
}

pub fn capability_hash(capability: &str) -> String {
    hex::encode(Sha256::digest(capability.as_bytes()))
}

fn key_file() -> PathBuf {
    laravel::config().app.base_path.join(KEY_FILE)
}

fn key() -> laravel::Result<Vec<u8>> {
    let file = key_file();
    match std::fs::read_to_string(&file) {
        Ok(text) => parse_key(&file, &text),
        Err(error) if error.kind() == ErrorKind::NotFound => create_key(&file),
        Err(_) => Err(cannot_read(&file)),
    }
}

fn parse_key(file: &Path, text: &str) -> laravel::Result<Vec<u8>> {
    let text = text.trim();
    let valid = text.len() == KEY_BYTES * 2
        && text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));
    match hex::decode(text) {
        Ok(key) if valid => Ok(key),
        _ => Err(laravel::Error::msg(format!(
            "The secret capability key at {} is not a valid key",
            file.display()
        ))),
    }
}

fn create_key(file: &Path) -> laravel::Result<Vec<u8>> {
    let key: [u8; KEY_BYTES] = rand::random();
    let created = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(file);
    match created {
        Ok(mut handle) => {
            handle.write_all(hex::encode(key).as_bytes())?;
            Ok(key.to_vec())
        }
        // another process created it first; use theirs
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {
            let text = std::fs::read_to_string(file).map_err(|_| cannot_read(file))?;
            parse_key(file, &text)
        }
        Err(error) => Err(error.into()),
    }
}

fn cannot_read(file: &Path) -> laravel::Error {
    laravel::Error::msg(format!(
        "Cannot read the secret capability key at {}",
        file.display()
    ))
}
