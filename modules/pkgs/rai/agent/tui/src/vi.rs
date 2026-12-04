#[derive(Clone, Copy, Debug)]
pub struct Range {
    pub start: usize,
    pub end: usize,
    pub linewise: bool,
}

pub fn line_start(t: &[char], off: usize) -> usize {
    t[..off.min(t.len())]
        .iter()
        .rposition(|&c| c == '\n')
        .map(|p| p + 1)
        .unwrap_or(0)
}

pub fn line_end(t: &[char], off: usize) -> usize {
    let off = off.min(t.len());
    t[off..]
        .iter()
        .position(|&c| c == '\n')
        .map(|p| off + p)
        .unwrap_or(t.len())
}

pub fn first_non_blank(t: &[char], ls: usize) -> usize {
    let mut p = ls;
    while p < t.len() && (t[p] == ' ' || t[p] == '\t') {
        p += 1;
    }
    p
}

pub fn line_index(t: &[char], off: usize) -> usize {
    t[..off.min(t.len())].iter().filter(|&&c| c == '\n').count()
}

pub fn line_offset(t: &[char], line: usize) -> usize {
    let mut off = 0;
    for _ in 0..line {
        match t[off..].iter().position(|&c| c == '\n') {
            Some(p) => off += p + 1,
            None => break,
        }
    }
    off
}

pub fn cls(ch: Option<char>, big: bool) -> i8 {
    match ch {
        None => -1,
        Some(c) if c.is_whitespace() => 0,
        Some(_) if big => 1,
        Some(c) if c.is_alphanumeric() || c == '_' => 1,
        Some(_) => 2,
    }
}

fn at(t: &[char], i: isize) -> Option<char> {
    if i < 0 { None } else { t.get(i as usize).copied() }
}

pub fn word_forward(t: &[char], off: usize, big: bool) -> usize {
    let mut p = off;
    let c = cls(t.get(p).copied(), big);
    if c > 0 {
        while p < t.len() && cls(Some(t[p]), big) == c {
            p += 1;
        }
    }
    while p < t.len() && cls(Some(t[p]), big) == 0 {
        if t[p] == '\n' && t.get(p + 1) == Some(&'\n') {
            return p + 1;
        }
        p += 1;
    }
    p
}

pub fn word_end(t: &[char], off: usize, big: bool) -> usize {
    if t.is_empty() {
        return 0;
    }
    let mut p = off + 1;
    while p < t.len() && cls(Some(t[p]), big) == 0 {
        p += 1;
    }
    let c = cls(t.get(p).copied(), big);
    while p + 1 < t.len() && cls(Some(t[p + 1]), big) == c {
        p += 1;
    }
    p.min(t.len() - 1)
}

pub fn word_back(t: &[char], off: usize, big: bool) -> usize {
    let mut p = off as isize - 1;
    while p > 0 && cls(at(t, p), big) == 0 {
        p -= 1;
    }
    let c = cls(at(t, p), big);
    while p > 0 && cls(at(t, p - 1), big) == c {
        p -= 1;
    }
    p.max(0) as usize
}

pub fn brackets(k: char) -> Option<(char, char)> {
    match k {
        '(' | ')' | 'b' => Some(('(', ')')),
        '[' | ']' => Some(('[', ']')),
        '{' | '}' | 'B' => Some(('{', '}')),
        '<' | '>' => Some(('<', '>')),
        _ => None,
    }
}

pub fn match_pair(t: &[char], off: usize) -> Option<usize> {
    let le = line_end(t, off);
    let mut p = off;
    while p < le && !"()[]{}".contains(t[p]) {
        p += 1;
    }
    if p >= le {
        return None;
    }
    let (o, c) = brackets(t[p])?;
    let mut depth = 0;
    if t[p] == o {
        for (i, &ch) in t.iter().enumerate().skip(p) {
            if ch == o {
                depth += 1;
            } else if ch == c {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
        }
    } else {
        for i in (0..=p).rev() {
            if t[i] == c {
                depth += 1;
            } else if t[i] == o {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
        }
    }
    None
}

pub fn swap_case(s: &[char]) -> Vec<char> {
    s.iter()
        .flat_map(|&c| {
            let up: Vec<char> = c.to_uppercase().collect();
            if up == [c] { c.to_lowercase().collect() } else { up }
        })
        .collect()
}

pub fn lower(s: &[char]) -> Vec<char> {
    s.iter().flat_map(|c| c.to_lowercase()).collect()
}

pub fn upper(s: &[char]) -> Vec<char> {
    s.iter().flat_map(|c| c.to_uppercase()).collect()
}

pub fn word_object(t: &[char], off: usize, inner: bool, big: bool) -> Option<Range> {
    let ls = line_start(t, off);
    let le = line_end(t, off);
    if le == ls {
        return None;
    }
    let o = off.min(le - 1);
    let c = cls(Some(t[o]), big);
    let mut s = o;
    let mut e = o + 1;
    let k = |i: usize| cls(t.get(i).copied(), big);
    while s > ls && k(s - 1) == c {
        s -= 1;
    }
    while e < le && k(e) == c {
        e += 1;
    }
    if !inner {
        if c == 0 {
            let c2 = k(e);
            while e < le && k(e) == c2 {
                e += 1;
            }
        } else if e < le && k(e) == 0 {
            while e < le && k(e) == 0 {
                e += 1;
            }
        } else {
            while s > ls && k(s - 1) == 0 {
                s -= 1;
            }
        }
    }
    Some(Range { start: s, end: e, linewise: false })
}

pub fn quote_object(t: &[char], off: usize, inner: bool, q: char) -> Option<Range> {
    let ls = line_start(t, off);
    let le = line_end(t, off);
    let qs: Vec<usize> = (ls..le)
        .filter(|&i| t[i] == q && (i == 0 || t[i - 1] != '\\'))
        .collect();
    let (a, b) = if let Some(i) = qs.iter().position(|&x| x == off) {
        if i % 2 == 0 {
            (Some(qs[i]), qs.get(i + 1).copied())
        } else {
            (Some(qs[i - 1]), Some(qs[i]))
        }
    } else {
        let before = qs.iter().copied().filter(|&x| x < off).last();
        let after = qs.iter().position(|&x| x > off);
        match (before, after) {
            (Some(b), Some(a)) => (Some(b), Some(qs[a])),
            (None, Some(a)) => (Some(qs[a]), qs.get(a + 1).copied()),
            _ => (None, None),
        }
    };
    let (a, b) = (a?, b?);
    if inner {
        return Some(Range { start: a + 1, end: b, linewise: false });
    }
    let blank = |i: usize| t.get(i).is_some_and(|&c| c == ' ' || c == '\t');
    let mut s = a;
    let mut e = b + 1;
    if blank(e) {
        while blank(e) {
            e += 1;
        }
    } else {
        while s > ls && blank(s - 1) {
            s -= 1;
        }
    }
    Some(Range { start: s, end: e, linewise: false })
}

pub fn bracket_object(t: &[char], off: usize, inner: bool, (o, c): (char, char), op: &str) -> Option<Range> {
    let mut s = None;
    if t.get(off) == Some(&o) {
        s = Some(off);
    } else {
        let mut depth = 0;
        for i in (0..off.min(t.len())).rev() {
            if t[i] == c {
                depth += 1;
            } else if t[i] == o {
                if depth == 0 {
                    s = Some(i);
                    break;
                }
                depth -= 1;
            }
        }
    }
    let s = s?;
    let mut e = None;
    let mut depth = 0;
    for (i, &ch) in t.iter().enumerate().skip(s + 1) {
        if ch == o {
            depth += 1;
        } else if ch == c {
            if depth == 0 {
                e = Some(i);
                break;
            }
            depth -= 1;
        }
    }
    let e = e?;
    if !inner {
        return Some(Range { start: s, end: e + 1, linewise: false });
    }
    let mut a = s + 1;
    let mut b = e;
    if t.get(a) == Some(&'\n') {
        a += 1;
        let ce = line_start(t, e);
        if ce > a && t[ce..e].iter().all(|&c| c == ' ' || c == '\t') {
            b = if op == "c" { ce - 1 } else { ce };
        }
    }
    Some(Range { start: a, end: a.max(b), linewise: false })
}

pub fn find_char(t: &[char], off: usize, m: char, ch: char, n: usize, repeat: bool) -> Option<usize> {
    let ls = line_start(t, off) as isize;
    let le = line_end(t, off) as isize;
    let fwd = m == 'f' || m == 't';
    let mut p = off as isize;
    if repeat && m == 't' {
        p += 1;
    }
    if repeat && m == 'T' {
        p -= 1;
    }
    for _ in 0..n {
        let q = if fwd {
            let from = (p + 1).max(0) as usize;
            t.iter().skip(from).position(|&c| c == ch).map(|i| (from + i) as isize)
        } else if p - 1 < ls {
            None
        } else {
            (0..p as usize).rev().find(|&i| t[i] == ch).map(|i| i as isize)
        };
        let q = q?;
        if q < ls || q >= le {
            return None;
        }
        p = q;
    }
    Some(match m {
        't' => p - 1,
        'T' => p + 1,
        _ => p,
    } as usize)
}
