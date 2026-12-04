use rai_protocol::Completion;

const DELIMITERS: &[char] = &[' ', '\t', '"', '\'', '='];
const BASH_DELIMITERS: &[char] = &[' ', '\t', '"', '\'', '=', '|', ';', '&', '<', '>', '(', ')'];

#[derive(Clone, Debug)]
pub struct Word {
    pub start: usize,
    pub prefix: String,
    pub quoted: bool,
    pub bash: bool,
}

fn delimiters(bash: bool) -> &'static [char] {
    if bash { BASH_DELIMITERS } else { DELIMITERS }
}

pub fn word(before: &[char], bash: bool) -> Option<Word> {
    let delims = delimiters(bash);
    let line_start = before.iter().rposition(|&c| c == '\n').map_or(0, |i| i + 1);
    let line = &before[line_start..];

    let mut open_quote = None;
    for (i, &c) in line.iter().enumerate() {
        if c == '"' {
            open_quote = match open_quote {
                Some(_) => None,
                None => Some(i),
            };
        }
    }

    let (mut start, quoted) = match open_quote {
        Some(q) if q == 0 || delims.contains(&line[q - 1]) => (q, true),
        _ => (
            line.iter().rposition(|c| delims.contains(c)).map_or(0, |i| i + 1),
            false,
        ),
    };
    if bash && !quoted && before[..line_start + start].iter().all(|c| c.is_whitespace()) {
        while line.get(start) == Some(&'!') {
            start += 1;
        }
    }

    let body = if quoted { start + 1 } else { start };
    let prefix: String = line[body..].iter().collect();
    (!prefix.is_empty()).then(|| Word {
        start: line_start + start,
        prefix,
        quoted,
        bash,
    })
}

pub fn render(value: &str, word: &Word, finished: bool) -> String {
    let quote = word.quoted || value.contains(delimiters(word.bash));
    match (quote, finished) {
        (true, true) => format!("\"{value}\" "),
        (true, false) => format!("\"{value}"),
        (false, true) => format!("{value} "),
        (false, false) => value.to_string(),
    }
}

pub fn common_prefix(items: &[Completion]) -> String {
    let Some(first) = items.first() else {
        return String::new();
    };
    let mut len = first.value.len();
    for item in &items[1..] {
        len = first
            .value
            .char_indices()
            .zip(item.value.chars())
            .take_while(|((i, a), b)| *i < len && a == b)
            .last()
            .map_or(0, |((i, a), _)| i + a.len_utf8());
    }
    first.value[..len].to_string()
}

pub fn label(item: &Completion) -> String {
    let name = item.value.trim_end_matches('/');
    let name = name.rsplit('/').next().unwrap_or(name);
    if item.dir { format!("{name}/") } else { name.to_string() }
}
