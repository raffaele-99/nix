use rai_protocol::Completion;
use rai_sandbox::{ExecRequest, ExecStatus, Sandbox};
use tokio_util::sync::CancellationToken;

const TIMEOUT: f64 = 2.0;

pub async fn complete(sandbox: &dyn Sandbox, prefix: &str) -> Vec<Completion> {
    let (dir, filter) = match prefix.rfind('/') {
        Some(i) => prefix.split_at(i + 1),
        None if prefix == "~" => ("~/", ""),
        None => ("", prefix),
    };
    let out = sandbox
        .exec(
            ExecRequest {
                command: format!("ls -1ApL -- {} 2>/dev/null", dir_arg(dir)),
                timeout: Some(TIMEOUT),
            },
            CancellationToken::new(),
        )
        .await;
    if !matches!(out.status, ExecStatus::Exited(_)) {
        return vec![];
    }
    let filter = filter.to_lowercase();
    let mut items: Vec<Completion> = String::from_utf8_lossy(&out.output)
        .lines()
        .filter_map(|line| {
            let (name, dir_entry) = match line.strip_suffix('/') {
                Some(name) => (name, true),
                None => (line, false),
            };
            let keep =
                !name.is_empty() && name != ".git" && name.to_lowercase().starts_with(&filter);
            keep.then(|| Completion {
                value: format!("{dir}{name}{}", if dir_entry { "/" } else { "" }),
                dir: dir_entry,
            })
        })
        .collect();
    items.sort_by(|a, b| b.dir.cmp(&a.dir).then_with(|| a.value.cmp(&b.value)));
    items
}

fn dir_arg(dir: &str) -> String {
    if dir.is_empty() {
        return ".".to_string();
    }
    match dir.strip_prefix("~/") {
        Some(rest) => format!("\"$HOME\"/{}", sh_quote(rest)),
        None => sh_quote(dir),
    }
}

fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}
