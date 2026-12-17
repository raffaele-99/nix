use std::{
    fs,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
};

use anyhow::{Context, Result, bail};
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::{
    config::SandboxConfig,
    env_var,
    flags::{Mode, Shared},
    process,
    volumes::{VolAccess, ensure_dir, ensure_file, volume},
    workspace::{self, Workspace},
};

const IMAGE_BUILDER: &str = "nixos/nix:2.31.2";

pub struct Running {
    pub child: Child,
    pub container: String,
}

fn cache_root() -> Result<PathBuf> {
    let root = workspace::home()?.join(".cache/rai-sandbox");
    fs::create_dir_all(&root).with_context(|| format!("Failed to create {}", root.display()))?;
    Ok(root)
}

fn ensure_image() -> Result<String> {
    let image = env_var("SPRRW_RAI_IMAGE")?;
    let inspect = Command::new("docker")
        .args(["image", "inspect", image.as_str()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    if matches!(inspect, Ok(status) if status.success()) {
        return Ok(image);
    }

    let cache = cache_root()?;
    let lock = workspace::lock_file(&cache.join("image.lock"))?;
    lock.lock().context("Failed to lock sandbox image cache")?;

    let inspect = Command::new("docker")
        .args(["image", "inspect", image.as_str()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    if matches!(inspect, Ok(status) if status.success()) {
        return Ok(image);
    }

    let nix = env_var("SPRRW_RAI_IMAGE_NIX")?;
    let rev = env_var("SPRRW_RAI_NIXPKGS_REV")?;
    let tag = image
        .rsplit_once(':')
        .map(|(_, tag)| tag)
        .unwrap_or(&image)
        .to_string();

    // Copy contents only: `fs::copy` would carry over the read-only mode of the
    // /nix/store source, making the staged file impossible to overwrite on the
    // next rebuild. Remove any stale (possibly read-only) copy first.
    let image_nix = cache.join("image.nix");
    match fs::remove_file(&image_nix) {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => {
            return Err(err)
                .with_context(|| format!("Failed to remove stale {}", image_nix.display()));
        }
    }
    let contents = fs::read(&nix).with_context(|| format!("Failed to read {nix}"))?;
    fs::write(&image_nix, contents)
        .with_context(|| format!("Failed to stage {}", image_nix.display()))?;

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
        .context("Failed to build the sandbox image")?;

    let stdout = build.stdout.take().expect("piped stdout");
    let mut load = Command::new("docker")
        .arg("load")
        .stdin(Stdio::from(stdout))
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .spawn()
        .context("Failed to load the sandbox image")?;

    let build_status = build
        .wait()
        .context("Failed to wait for the sandbox image build")?;
    let load_status = load
        .wait()
        .context("Failed to wait for the sandbox image load")?;
    if !build_status.success() || !load_status.success() {
        bail!("Failed to build sandbox image {image}");
    }
    Ok(image)
}

fn container_name(workspace: &Workspace, id: &str) -> String {
    let digest = format!(
        "{:x}",
        Sha256::digest(workspace.dir.to_string_lossy().as_bytes())
    );
    format!("rai-{}-{id}", &digest[..12])
}

fn protect_git(cwd: &Path, cmd: &mut Command) -> Result<()> {
    let git = cwd.join(".git");
    if fs::symlink_metadata(&git).is_ok_and(|m| m.file_type().is_symlink()) {
        bail!(
            "refusing to mount {}: {} is a symlink and can't be made read-only",
            cwd.display(),
            git.display()
        );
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
    shared: Option<Shared>,
    config: &SandboxConfig,
) -> Result<Running> {
    let mode = shared.map_or(Mode::Session, Mode::from);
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
    .with_context(|| format!("Failed to write {}", meta.display()))?;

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
        .with_context(|| format!("Failed to start sandbox {id}"))?;
    if !output.status.success() {
        bail!(
            "Failed to start sandbox {id}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }

    let child = Command::new("docker")
        .args(["wait", container.as_str()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("Failed to watch sandbox {id}"))?;

    Ok(Running { child, container })
}

fn is_ready(container: &str) -> bool {
    let running = Command::new("docker")
        .args(["inspect", "-f", "{{.State.Running}}", container])
        .output();
    if !matches!(&running, Ok(out) if out.status.success() && String::from_utf8_lossy(&out.stdout).trim() == "true")
    {
        return false;
    }
    let ready = Command::new("docker")
        .args(["exec", container, "test", "-e", "/run/pi-sandbox-ready"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    matches!(ready, Ok(status) if status.success())
}

pub fn wait_ready(workspace: &Workspace, id: &str, child: &mut Child) -> Result<()> {
    let container = container_name(workspace, id);
    process::wait_until(
        child,
        "session sandbox",
        &workspace.tools_log_file(),
        || is_ready(&container).then_some(()),
    )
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
