use std::io::{Read, Write};

fn main() {
    let mut signals = signal_hook::iterator::Signals::new([signal_hook::consts::SIGTERM]).unwrap();
    std::thread::spawn(move || {
        signals.forever().next();
        std::process::exit(0);
    });
    for stream in std::net::TcpListener::bind("0.0.0.0:8080").unwrap().incoming() {
        let mut stream = stream.unwrap();
        let _ = stream.read(&mut [0; 4096]);
        let (uid, pid, cwd) = (unsafe { libc::getuid() }, std::process::id(), std::env::current_dir().unwrap());
        let text = format!("Ada's shop, uid={uid} pid={pid} cwd={}\n", cwd.display());
        let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}", text.len());
    }
}
