//! Stands in for `vekktord` in `vktr`'s tests: `run` (home in `VKTR_HOME`) serves 200 to every request and
//! writes the pid and port files; `--home <h> pair:create --json` prints a pairing token line.
//! `FAKE_VEKKTORD_UP_DELAY_MS` holds every answer back that long after the files are written, the
//! way a busy or restarting daemon is alive but slow to answer `/up`.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::ExitCode;

fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
    match arguments.as_slice() {
        ["run"] => match std::env::var_os("VKTR_HOME") {
            Some(home) => run(PathBuf::from(home)),
            None => ExitCode::from(2),
        },
        ["--home", _, "pair:create", "--json"] => {
            println!(
                "{}",
                include_str!("../../../protocol/testdata/contracts/pairing-token.json").trim()
            );
            ExitCode::SUCCESS
        }
        _ => ExitCode::from(2),
    }
}

fn run(home: PathBuf) -> ExitCode {
    let recorded = std::fs::read_to_string(home.join("vekktord.port"))
        .ok()
        .and_then(|text| text.trim().parse::<u16>().ok());
    let listener = recorded
        .and_then(|port| TcpListener::bind(("127.0.0.1", port)).ok())
        .unwrap_or_else(|| TcpListener::bind(("127.0.0.1", 0)).expect("bind"));
    let port = listener.local_addr().expect("address").port();
    std::fs::write(home.join("vekktord.pid"), std::process::id().to_string()).expect("pid file");
    std::fs::write(home.join("vekktord.port"), port.to_string()).expect("port file");
    if let Some(delay) = std::env::var("FAKE_VEKKTORD_UP_DELAY_MS")
        .ok()
        .and_then(|text| text.parse().ok())
    {
        std::thread::sleep(std::time::Duration::from_millis(delay));
    }
    for stream in listener.incoming() {
        let Ok(mut stream) = stream else { continue };
        BufReader::new(&stream).read_line(&mut String::new()).ok();
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .ok();
    }
    ExitCode::SUCCESS
}
