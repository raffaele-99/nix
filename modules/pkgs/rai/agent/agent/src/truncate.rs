pub const MAX_LINES: usize = 2000;
pub const MAX_BYTES: usize = 50 * 1024;

pub struct Truncated {
    pub text: String,
    pub shown: usize,
    pub total: usize,
    pub truncated: bool,
}

fn lines(text: &str) -> Vec<&str> {
    match text.strip_suffix('\n').unwrap_or(text) {
        "" => vec![],
        text => text.split('\n').collect(),
    }
}

fn keep<'a>(
    lines: impl Iterator<Item = &'a str>,
    cut: impl Fn(&'a str) -> &'a str,
) -> (Vec<&'a str>, bool) {
    let mut kept = vec![];
    let mut bytes = 0;
    for line in lines {
        if kept.len() >= MAX_LINES {
            return (kept, true);
        }
        if bytes + line.len() + 1 > MAX_BYTES {
            if kept.is_empty() {
                kept.push(cut(line));
            }
            return (kept, true);
        }
        bytes += line.len() + 1;
        kept.push(line);
    }
    (kept, false)
}

fn finish(kept: Vec<&str>, total: usize, truncated: bool) -> Truncated {
    Truncated {
        shown: kept.len(),
        text: kept.join("\n"),
        total,
        truncated,
    }
}

pub fn head(text: &str) -> Truncated {
    let lines = lines(text);
    let (kept, truncated) = keep(lines.iter().copied(), |l| {
        &l[..l.floor_char_boundary(MAX_BYTES)]
    });
    finish(kept, lines.len(), truncated)
}

pub fn tail(text: &str) -> Truncated {
    let lines = lines(text);
    let (mut kept, truncated) = keep(lines.iter().rev().copied(), |l| {
        &l[l.ceil_char_boundary(l.len() - MAX_BYTES)..]
    });
    kept.reverse();
    finish(kept, lines.len(), truncated)
}
