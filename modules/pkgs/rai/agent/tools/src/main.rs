use std::{
    collections::HashMap,
    fs,
    io::{BufRead, BufReader, PipeReader, Read, Write},
    os::{
        fd::{AsRawFd, RawFd},
        unix::{
            fs::PermissionsExt,
            net::{UnixListener, UnixStream},
            process::CommandExt,
        },
    },
    path::Path,
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

use base64::prelude::*;
use rai_tools::{Message, Request};
use wait_timeout::ChildExt;

const CONNECT_GRACE_MS: libc::c_int = 60_000;

type Writer = Arc<Mutex<UnixStream>>;
type Jobs = Arc<Mutex<HashMap<u64, i32>>>;

fn send(writer: &Writer, msg: Message) -> bool {
    let mut line = serde_json::to_string(&msg).expect("Failed to serialize message");
    line.push('\n');
    writer.lock().unwrap().write_all(line.as_bytes()).is_ok()
}

fn readable(fd: RawFd, timeout_ms: libc::c_int) -> bool {
    let mut fds = [libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    }];
    unsafe { libc::poll(fds.as_mut_ptr(), 1, timeout_ms) > 0 }
}

fn stream_output(mut reader: PipeReader, id: u64, writer: &Writer, stop: &AtomicBool) {
    let mut buf = [0u8; 65536];
    loop {
        let stopping = stop.load(Ordering::SeqCst);
        if !readable(reader.as_raw_fd(), if stopping { 0 } else { 50 }) {
            if stopping {
                break;
            }
            continue;
        }
        match reader.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let data = BASE64_STANDARD.encode(&buf[..n]);
                if !send(writer, Message::Output { id, data }) {
                    break;
                }
            }
        }
    }
}

fn kill_group(pgid: i32) {
    unsafe {
        libc::killpg(pgid, libc::SIGKILL);
    }
}

fn spawn_command(command: &str) -> std::io::Result<(Child, PipeReader)> {
    let (reader, writer) = std::io::pipe()?;
    let mut cmd = Command::new("bash");
    cmd.arg("-c")
        .arg(command)
        .stdin(Stdio::null())
        .stdout(writer.try_clone()?)
        .stderr(writer);
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    Ok((cmd.spawn()?, reader))
}

fn start_job(id: u64, command: &str, timeout: Option<f64>, writer: &Writer, jobs: &Jobs) {
    let timeout = match timeout.map(Duration::try_from_secs_f64).transpose() {
        Ok(timeout) => timeout,
        Err(e) => {
            let message = format!("invalid timeout: {e}");
            send(writer, Message::Error { id, message });
            return;
        }
    };
    let (child, output) = match spawn_command(command) {
        Ok(spawned) => spawned,
        Err(e) => {
            let message = e.to_string();
            send(writer, Message::Error { id, message });
            return;
        }
    };
    jobs.lock().unwrap().insert(id, child.id() as i32);
    let writer = writer.clone();
    let jobs = jobs.clone();
    thread::spawn(move || wait_job(id, child, output, timeout, &writer, &jobs));
}

fn wait_job(
    id: u64,
    mut child: Child,
    output: PipeReader,
    timeout: Option<Duration>,
    writer: &Writer,
    jobs: &Jobs,
) {
    let pgid = child.id() as i32;
    let stop = Arc::new(AtomicBool::new(false));
    let reader = {
        let writer = writer.clone();
        let stop = stop.clone();
        thread::spawn(move || stream_output(output, id, &writer, &stop))
    };

    let status = match timeout {
        Some(t) => child.wait_timeout(t),
        None => child.wait().map(Some),
    }
    .expect("Failed to wait on process");
    if status.is_none() {
        kill_group(pgid);
        let _ = child.wait();
    }

    let aborted = jobs.lock().unwrap().remove(&id).is_none();
    stop.store(true, Ordering::SeqCst);
    let _ = reader.join();

    let msg = match (aborted, status, timeout) {
        (true, _, _) => Message::Aborted { id },
        (false, None, Some(t)) => Message::TimedOut {
            id,
            secs: t.as_secs_f64(),
        },
        (false, status, _) => Message::Exit {
            id,
            code: status.and_then(|s| s.code()).unwrap_or(-1),
        },
    };
    send(writer, msg);
}

fn handle_connection(stream: UnixStream) {
    let writer: Writer = Arc::new(Mutex::new(
        stream.try_clone().expect("Failed to clone connection"),
    ));
    let jobs: Jobs = Arc::default();

    for line in BufReader::new(stream).lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        match serde_json::from_str::<Request>(&line) {
            Ok(Request::Exec {
                id,
                command,
                timeout,
            }) => start_job(id, &command, timeout, &writer, &jobs),
            Ok(Request::Abort { id }) => {
                if let Some(pgid) = jobs.lock().unwrap().remove(&id) {
                    kill_group(pgid);
                }
            }
            Err(e) => eprintln!("invalid request: {e}"),
        }
    }

    for pgid in jobs.lock().unwrap().values() {
        kill_group(*pgid);
    }
}

fn serve(path: &Path) -> Result<(), String> {
    let _ = fs::remove_file(path);

    let listener = UnixListener::bind(path)
        .map_err(|e| format!("Failed to bind socket {}: {e}", path.display()))?;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));

    if !readable(listener.as_raw_fd(), CONNECT_GRACE_MS) {
        let _ = fs::remove_file(path);
        return Err("No connection within the startup grace period".to_string());
    }

    let (stream, _) = listener
        .accept()
        .map_err(|e| format!("Failed to accept connection: {e}"))?;
    drop(listener);
    let _ = fs::remove_file(path);

    handle_connection(stream);
    Ok(())
}

fn main() {
    let Some(socket_path) = std::env::args().nth(1) else {
        eprintln!("usage: rai-tools <socket>");
        std::process::exit(2);
    };

    if let Err(e) = serve(Path::new(&socket_path)) {
        eprintln!("{e}");
        std::process::exit(1);
    }
}
