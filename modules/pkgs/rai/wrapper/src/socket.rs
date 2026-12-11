use std::{
    io::Read,
    os::unix::net::UnixStream,
    path::Path,
    thread,
    time::Duration,
};

const GREETING_TIMEOUT: Duration = Duration::from_secs(5);

pub fn hold_connection(socket: &Path) -> Option<UnixStream> {
    let mut stream = UnixStream::connect(socket).ok()?;
    stream.set_read_timeout(Some(GREETING_TIMEOUT)).ok()?;
    let mut byte = [0u8; 1];
    if !matches!(stream.read(&mut byte), Ok(1)) {
        return None;
    }
    stream.set_read_timeout(None).ok()?;
    Some(stream)
}

pub fn drain(stream: UnixStream) -> UnixStream {
    if let Ok(mut reader) = stream.try_clone() {
        thread::spawn(move || {
            let mut buf = [0u8; 65536];
            while matches!(reader.read(&mut buf), Ok(n) if n > 0) {}
        });
    }
    stream
}
