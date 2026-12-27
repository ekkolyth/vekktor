use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use log::{Level, LevelFilter, Log, Metadata, Record, kv};
use serde_json::{Value, json};

const MAX_BYTES: u64 = 1024 * 1024;

struct DesktopLog(Mutex<PathBuf>);

pub fn init() {
    static LOGGER: OnceLock<DesktopLog> = OnceLock::new();
    let logger = LOGGER.get_or_init(|| {
        let path = runner_client::runner_list::client_file_path()
            .with_file_name("logs")
            .join("vekktor.log");
        DesktopLog(Mutex::new(path))
    });
    if log::set_logger(logger).is_ok() {
        log::set_max_level(LevelFilter::Warn);
    }
}

impl Log for DesktopLog {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        metadata.level() <= Level::Warn
            && matches!(
                metadata.target().split("::").next(),
                Some("vekktor" | "runner_client" | "thread_view")
            )
    }

    fn log(&self, record: &Record<'_>) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let mut entry = json!({
            "service": "vekktor",
            "component": record.target(),
            "level": record.level().as_str(),
            "time": std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs(),
            "message": record.args().to_string()
        });
        record.key_values().visit(&mut Fields(&mut entry)).ok();
        let line = format!("{entry}\n");
        let path = self.0.lock().expect("desktop log lock");
        if append(&path, line.as_bytes()).is_err() {
            io::stderr().write_all(line.as_bytes()).ok();
        }
    }

    fn flush(&self) {}
}

struct Fields<'a>(&'a mut Value);

impl<'k> kv::VisitSource<'k> for Fields<'_> {
    fn visit_pair(&mut self, key: kv::Key<'k>, value: kv::Value<'k>) -> Result<(), kv::Error> {
        self.0[key.as_str()] = value
            .to_u64()
            .map(Value::from)
            .unwrap_or_else(|| Value::from(value.to_string()));
        Ok(())
    }
}

fn append(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if bytes.len() as u64 > MAX_BYTES {
        return Err(io::ErrorKind::InvalidData.into());
    }
    platform::private_dir(path.parent().expect("log directory"))?;
    if path
        .metadata()
        .is_ok_and(|m| m.len() + bytes.len() as u64 > MAX_BYTES)
    {
        std::fs::rename(path, path.with_extension("log.1"))?;
    }
    platform::private_file()
        .append(true)
        .create(true)
        .open(path)?
        .write_all(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_warnings_keep_fields_and_rotate_private_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("logs/vekktor.log");
        let logger = DesktopLog(Mutex::new(path.clone()));
        append(&path, &vec![b'x'; MAX_BYTES as usize]).unwrap();
        let fields = [("attempt", 2_u64)];
        logger.log(
            &Record::builder()
                .target("runner_client")
                .level(Level::Warn)
                .args(format_args!("lost runner connection"))
                .key_values(&fields)
                .build(),
        );
        let record: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(record["attempt"], 2);
        assert_eq!(record["message"], "lost runner connection");
        assert_eq!(
            std::fs::metadata(path.with_extension("log.1"))
                .unwrap()
                .len(),
            MAX_BYTES
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(path.metadata().unwrap().permissions().mode() & 0o077, 0);
        }
    }
}
