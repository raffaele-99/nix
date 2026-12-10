use std::{
    env, fs,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread::sleep,
    time::{Duration, Instant},
};

use serde_json::json;
use sha2::{Digest, Sha256};

use crate::{
    config::SandboxConfig,
    flags::Mode,
    volumes::{VolAccess, ensure_dir, ensure_file, volume},
    workspace::Workspace,
};

const STARTUP_TIMEOUT: Duration = Duration::from_secs(30 * 60);
const IMAGE_BUILDER: &str = "nixos/nix:2.31.2";

pub struct Running {
    pub child: Child,
    pub container: String,
}

fn image() -> Result<String, String> {
    env::var("SPRRW_RAI_IMAGE").map_err(|_| "SPRRW_RAI_IMAGE is not set".to_string())
}

fn cache_root() -> Result<PathBuf, String> {
    let root = env::home_dir()
        .ok_or("Could not find home directory")?
        .join(".cache/rai-sandbox");
    fs::create_dir_all(&root).map_err(|e| format!("Failed to create {}: {e}", root.display()))?;
    Ok(root)
}

fn ensure_image() -> Result<String, String> {
    let image = image()?;
    let inspect = Command::new("docker")
        .args(["image", "inspect", image.as_str()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    if matches!(inspect, Ok(status) if status.success()) {
        return Ok(image);
    }

    let cache = cache_root()?;
    let lock = crate::lock::open(&cache.join("image.lock"))?;
    crate::lock::lock(&lock)?;

    let inspect = Command::new("docker")
        .args(["image", "inspect", image.as_str()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    if matches!(inspect, Ok(status) if status.success()) {
        return Ok(image);
    }

    let nix = env::var("SPRRW_RAI_IMAGE_NIX")
        .map_err(|_| "SPRRW_RAI_IMAGE_NIX is not set".to_string())?;
    let rev = env::var("SPRRW_RAI_NIXPKGS_REV")
        .map_err(|_| "SPRRW_RAI_NIXPKGS_REV is not set".to_string())?;
    let tag = image
        .rsplit_once(':')
        .map(|(_, tag)| tag)
        .unwrap_or(&image)
        .to_string();

    let image_nix = cache.join("image.nix");
    fs::copy(&nix, &image_nix)
        .map_err(|e| format!("Failed to stage {}: {e}", image_nix.display()))?;

    let image_mount = format!(
        "type=bind,source={},target=/src/image.nix,readonly",
        image_nix.display()
    );
    eprintln!(":: building {image} with Docker's Linux VM");
    let mut build = Command::new("docker")
        .args([
            "run",
            "--rm",
            "--platform",
            "linux/arm64",
            "--mount",
            image_mount.as_str(),
            "--mount",
            "type=volume,source=luca-pi-sandbox-nix,target=/nix",
            "--entrypoint",
            "/bin/sh",
            IMAGE_BUILDER,
            "-c",
            "out=\"$(nix-build /src/image.nix --no-out-link --option sandbox false \
             --argstr nixpkgsRev \"$1\" --argstr imageTag \"$2\")\" && cat \"$out\"",
            "rai-image",
            rev.as_str(),
            tag.as_str(),
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(|e| format!("Failed to build the sandbox image: {e}"))?;

    let stdout = build.stdout.take().expect("piped stdout");
    let mut load = Command::new("docker")
        .arg("load")
        .stdin(Stdio::from(stdout))
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(|e| format!("Failed to load the sandbox image: {e}"))?;

    let build_status = build
        .wait()
        .map_err(|e| format!("Failed to wait for the sandbox image build: {e}"))?;
    let load_status = load
        .wait()
        .map_err(|e| format!("Failed to wait for the sandbox image load: {e}"))?;
    if !build_status.success() || !load_status.success() {
        return Err(format!("Failed to build sandbox image {image}"));
    }
    Ok(image)
}

fn container_name(workspace: &Workspace, id: &str) -> String {
    let digest = Sha256::digest(workspace.dir.to_string_lossy().as_bytes());
    let hash: String = digest.iter().take(6).map(|b| format!("{b:02x}")).collect();
    format!("rai-{hash}-{id}")
}

fn protect_git(cwd: &Path, cmd: &mut Command) -> Result<(), String> {
    let git = cwd.join(".git");
    if fs::symlink_metadata(&git).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(format!(
            "refusing to mount {}: {} is a symlink and can't be made read-only",
            cwd.display(),
            git.display()
        ));
    }
    if git.is_file() {
        cmd.args(volume(git.display(), git.display(), VolAccess::Ro));
    } else if git.is_dir() {
        let hooks = git.join("hooks");
        let config = git.join("config");
        ensure_dir(&hooks)?;
        ensure_file(&config)?;
        cmd.args(volume(git.display(), git.display(), VolAccess::Rw));
        cmd.args(volume(config.display(), config.display(), VolAccess::Ro));
        cmd.args(volume(hooks.display(), hooks.display(), VolAccess::Ro));
    }
    Ok(())
}

pub fn spawn(
    workspace: &Workspace,
    id: &str,
    mode: Mode,
    config: &SandboxConfig,
) -> Result<Running, String> {
    let image = ensure_image()?;
    let container = container_name(workspace, id);

    let _ = Command::new("docker")
        .args(["rm", "-f", container.as_str()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();

    let meta = workspace.sandbox_meta(id);
    fs::write(
        &meta,
        json!({ "mode": mode.as_str(), "container": &container }).to_string(),
    )
    .map_err(|e| format!("Failed to write {}: {e}", meta.display()))?;

    let mut cmd = Command::new("docker");
    cmd.args(["run", "--detach", "--init", "--name", container.as_str()])
        .args([
            "--read-only",
            "--cap-drop=ALL",
            "--security-opt=no-new-privileges",
            "--tmpfs",
            "/tmp:rw,nosuid,nodev,size=512m",
            "--tmpfs",
            "/run:rw,nosuid,nodev,size=16m",
            "--tmpfs",
            "/root/.cache:rw,nosuid,nodev,size=256m",
        ]);

    if let Some(cwd) = &workspace.cwd {
        match mode {
            Mode::Ro => {
                cmd.args(volume(cwd.display(), cwd.display(), VolAccess::Ro));
            }
            Mode::Rw => {
                cmd.args(volume(cwd.display(), cwd.display(), VolAccess::Rw));
                protect_git(cwd, &mut cmd)?;
            }
            Mode::RwGit => {
                cmd.args(volume(cwd.display(), cwd.display(), VolAccess::Rw));
            }
            Mode::Session | Mode::None => {}
        }
        cmd.arg("--workdir").arg(cwd);
    } else {
        cmd.args(["--workdir", "/workspace"]);
    }
    config.apply(&mut cmd);
    cmd.arg(&image);

    let output = cmd
        .output()
        .map_err(|e| format!("Failed to start sandbox {id}: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "Failed to start sandbox {id}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }

    let child = Command::new("docker")
        .args(["wait", container.as_str()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Failed to watch sandbox {id}: {e}"))?;

    Ok(Running { child, container })
}

pub fn wait_ready(workspace: &Workspace, id: &str, child: &mut Child) -> Result<(), String> {
    let container = container_name(workspace, id);
    let log = workspace.tools_log_file();
    let deadline = Instant::now() + STARTUP_TIMEOUT;

    loop {
        if let Some(status) = child
            .try_wait()
            .map_err(|e| format!("Failed to poll the session sandbox: {e}"))?
        {
            return Err(format!(
                "Session sandbox exited before it was ready ({status}), see {}",
                log.display()
            ));
        }

        let running = Command::new("docker")
            .args(["inspect", "-f", "{{.State.Running}}", container.as_str()])
            .output();
        if matches!(&running, Ok(out) if out.status.success() && String::from_utf8_lossy(&out.stdout).trim() == "true")
        {
            let ready = Command::new("docker")
                .args([
                    "exec",
                    container.as_str(),
                    "test",
                    "-e",
                    "/run/pi-sandbox-ready",
                ])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            if matches!(ready, Ok(status) if status.success()) {
                return Ok(());
            }
        }

        if Instant::now() > deadline {
            return Err(format!(
                "Timed out waiting for the session sandbox, see {}",
                log.display()
            ));
        }

        sleep(Duration::from_millis(50));
    }
}

pub fn cleanup(workspace: &Workspace, id: &str) {
    let _ = fs::remove_file(workspace.sandbox_meta(id));
    let _ = fs::remove_dir_all(workspace.sandbox_dir(id));
    let _ = Command::new("docker")
        .args(["rm", "-f", container_name(workspace, id).as_str()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

pub fn terminate(sandbox: &mut Running) {
    let _ = Command::new("docker")
        .args(["rm", "-f", sandbox.container.as_str()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let _ = sandbox.child.kill();
    let _ = sandbox.child.wait();
}
