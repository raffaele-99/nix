use std::{
    collections::HashMap,
    fs,
    io::{BufRead, BufReader, Read, Write},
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
use rai_tools::{ABORTED, Message, Request, TIMEOUT_PREFIX};
use wait_timeout::ChildExt;

const CONNECT_GRACE_MS: libc::c_int = 60_000;

type Writer = Arc<Mutex<UnixStream>>;

struct Job {
    pgid: Option<i32>,
    aborted: bool,
}

type Jobs = Arc<Mutex<HashMap<u64, Job>>>;

fn send_msg(writer: &Writer, msg: Message) -> bool {
    let mut line = serde_json::to_string(&msg).expect("Failed to serialize message");
    line.push('\n');
    writer.lock().unwrap().write_all(line.as_bytes()).is_ok()
}

fn send_error(writer: &Writer, id: u64, message: String) -> bool {
    send_msg(writer, Message::Error { id, message })
}

fn readable(fd: RawFd, timeout_ms: libc::c_int) -> bool {
    let mut fds = [libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    }];
    unsafe { libc::poll(fds.as_mut_ptr(), 1, timeout_ms) > 0 }
}

fn stream_pipe<R: Read + AsRawFd>(
    mut reader: R,
    id: u64,
    wrap: fn(u64, String) -> Message,
    writer: &Writer,
    stop: &AtomicBool,
) {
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
                if !send_msg(writer, wrap(id, BASE64_STANDARD.encode(&buf[..n]))) {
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

fn spawn_command(command: &str) -> std::io::Result<Child> {
    let mut cmd = Command::new("bash");
    cmd.arg("-c")
        .arg(command)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }

    cmd.spawn()
}

fn abort(jobs: &Jobs, id: u64) {
    let mut jobs = jobs.lock().unwrap();
    if let Some(job) = jobs.get_mut(&id) {
        job.aborted = true;
        if let Some(pgid) = job.pgid {
            kill_group(pgid);
        }
    }
}

fn run_job(id: u64, command: String, timeout: Option<f64>, writer: Writer, jobs: Jobs) {
    let timeout = match timeout.map(Duration::try_from_secs_f64).transpose() {
        Ok(timeout) => timeout,
        Err(e) => {
            send_error(&writer, id, format!("invalid timeout: {e}"));
            return;
        }
    };

    jobs.lock().unwrap().insert(
        id,
        Job {
            pgid: None,
            aborted: false,
        },
    );

    let mut child = match spawn_command(&command) {
        Ok(c) => c,
        Err(e) => {
            jobs.lock().unwrap().remove(&id);
            send_error(&writer, id, e.to_string());
            return;
        }
    };
    let pgid = child.id() as i32;

    {
        let mut jobs = jobs.lock().unwrap();
        if let Some(job) = jobs.get_mut(&id) {
            job.pgid = Some(pgid);
            if job.aborted {
                kill_group(pgid);
            }
        }
    }

    let stdout = child.stdout.take().expect("Failed to capture stdout");
    let stderr = child.stderr.take().expect("Failed to capture stderr");

    let stop = Arc::new(AtomicBool::new(false));

    let out_writer = writer.clone();
    let err_writer = writer.clone();
    let out_stop = stop.clone();
    let err_stop = stop.clone();
    let out_thread = thread::spawn(move || {
        stream_pipe(
            stdout,
            id,
            |id, data| Message::Stdout { id, data },
            &out_writer,
            &out_stop,
        )
    });
    let err_thread = thread::spawn(move || {
        stream_pipe(
            stderr,
            id,
            |id, data| Message::Stderr { id, data },
            &err_writer,
            &err_stop,
        )
    });

    let mut timed_out = false;

    let status = match timeout {
        Some(t) => child.wait_timeout(t),
        None => child.wait().map(Some),
    };

    let exit_code = match status.expect("Failed to wait on process") {
        Some(status) => status.code().unwrap_or(-1),
        None => {
            timed_out = true;
            kill_group(pgid);
            let _ = child.wait();
            -1
        }
    };

    let aborted = jobs
        .lock()
        .unwrap()
        .remove(&id)
        .is_some_and(|job| job.aborted);

    stop.store(true, Ordering::SeqCst);
    let _ = out_thread.join();
    let _ = err_thread.join();

    if aborted {
        send_error(&writer, id, ABORTED.to_string());
    } else if timed_out {
        send_error(
            &writer,
            id,
            format!(
                "{TIMEOUT_PREFIX} after {}s",
                timeout.unwrap().as_secs_f64()
            ),
        );
    } else {
        send_msg(&writer, Message::Exit { id, code: exit_code });
    }
}

fn handle_connection(stream: UnixStream) {
    let writer: Writer = Arc::new(Mutex::new(
        stream.try_clone().expect("Failed to clone connection"),
    ));
    let jobs: Jobs = Arc::new(Mutex::new(HashMap::new()));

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
            }) => {
                let writer = writer.clone();
                let jobs = jobs.clone();
                thread::spawn(move || run_job(id, command, timeout, writer, jobs));
            }
            Ok(Request::Abort { id }) => abort(&jobs, id),
            Err(e) => eprintln!("invalid request: {e}"),
        }
    }

    for job in jobs.lock().unwrap().values() {
        if let Some(pgid) = job.pgid {
            kill_group(pgid);
        }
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
