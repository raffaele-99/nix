use ratatui::text::Span;

use crate::{markdown::highlight_file, theme::*};

struct Heredoc {
    delimiter: String,
    lang: String,
}

const INTERPRETERS: &[(&str, &str)] = &[
    ("python", "py"),
    ("node", "js"),
    ("deno", "ts"),
    ("bun", "ts"),
    ("ruby", "rb"),
    ("perl", "pl"),
    ("php", "php"),
    ("lua", "lua"),
    ("bash", "sh"),
    ("sh", "sh"),
    ("zsh", "sh"),
    ("psql", "sql"),
    ("sqlite3", "sql"),
    ("jq", "json"),
];

pub fn highlight(command: &str) -> Vec<Span<'static>> {
    let mut out: Vec<Vec<Span<'static>>> = vec![];
    let mut shell: Vec<&str> = vec![];
    let lines: Vec<&str> = command.split('\n').collect();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        shell.push(line);
        i += 1;
        for doc in heredocs(line) {
            flush(&mut shell, &mut out);
            let start = i;
            while i < lines.len() && lines[i].trim() != doc.delimiter {
                i += 1;
            }
            out.extend(highlight_file(&lines[start..i].join("\n"), &doc.lang));
            if i < lines.len() {
                out.push(vec![Span::styled(lines[i].to_string(), fg(SYNTAX_OPERATOR))]);
                i += 1;
            }
        }
    }
    flush(&mut shell, &mut out);

    let mut spans = vec![];
    for (n, line) in out.into_iter().enumerate() {
        if n > 0 {
            spans.push(Span::raw("\n"));
        }
        spans.extend(line);
    }
    spans
}

fn flush(shell: &mut Vec<&str>, out: &mut Vec<Vec<Span<'static>>>) {
    if shell.is_empty() {
        return;
    }
    out.extend(highlight_file(&shell.join("\n"), "sh"));
    shell.clear();
}

fn heredocs(line: &str) -> Vec<Heredoc> {
    let chars: Vec<char> = line.chars().collect();
    let mut docs = vec![];
    let mut i = 0;
    while i + 1 < chars.len() {
        let is_heredoc = chars[i] == '<'
            && chars[i + 1] == '<'
            && chars.get(i + 2) != Some(&'<')
            && (i == 0 || chars[i - 1] != '<');
        if !is_heredoc {
            i += 1;
            continue;
        }
        let before: String = chars[..i].iter().collect();
        let mut j = i + 2;
        if chars.get(j) == Some(&'-') {
            j += 1;
        }
        while chars.get(j) == Some(&' ') {
            j += 1;
        }
        let quote = chars.get(j).copied().filter(|c| *c == '\'' || *c == '"');
        if quote.is_some() {
            j += 1;
        }
        let start = j;
        while j < chars.len() && (chars[j].is_alphanumeric() || chars[j] == '_' || chars[j] == '-') {
            j += 1;
        }
        let delimiter: String = chars[start..j].iter().collect();
        if quote.is_some() && chars.get(j) == quote.as_ref() {
            j += 1;
        }
        if !delimiter.is_empty() {
            let segment = before.rsplit(['|', ';', '&']).next().unwrap_or(&before);
            let rest: String = chars[j..].iter().collect();
            let lang = target(&format!("{segment} {rest}"))
                .or_else(|| interpreter(segment))
                .unwrap_or_else(|| "txt".to_string());
            docs.push(Heredoc { delimiter, lang });
        }
        i = j.max(i + 2);
    }
    docs
}

fn unquote(s: &str) -> &str {
    s.trim_matches(|c| c == '\'' || c == '"')
}

fn file_name(path: &str) -> Option<String> {
    let path = unquote(path);
    let name = path.rsplit('/').next()?;
    (!name.is_empty() && !path.starts_with('&') && !path.starts_with("/dev/"))
        .then(|| name.to_string())
}

fn target(text: &str) -> Option<String> {
    let tokens: Vec<&str> = text.split_whitespace().collect();
    let mut i = 0;
    while i < tokens.len() {
        let token = tokens[i];
        if token == "tee"
            && let Some(path) = tokens[i + 1..].iter().find(|t| !t.starts_with('-') && !t.starts_with('<'))
        {
            return file_name(path);
        }
        let redirect = token.trim_start_matches(|c: char| c.is_ascii_digit());
        if let Some(path) = redirect.strip_prefix('>') {
            let path = path.trim_start_matches('>').trim_start_matches('|');
            let path = if path.is_empty() { tokens.get(i + 1).copied() } else { Some(path) };
            if let Some(name) = path.and_then(file_name) {
                return Some(name);
            }
        }
        i += 1;
    }
    None
}

fn interpreter(segment: &str) -> Option<String> {
    segment.split(|c: char| c.is_whitespace() || "()`=;{}".contains(c)).find_map(|token| {
        let base = unquote(token).rsplit('/').next()?;
        let base = base.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
        INTERPRETERS
            .iter()
            .find(|(name, _)| *name == base)
            .map(|(_, lang)| lang.to_string())
    })
}
