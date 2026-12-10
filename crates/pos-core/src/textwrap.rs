//! Python's `textwrap.wrap(text, width)` with its defaults (3.12 rules), because a product name
//! that wraps on the pickup ticket must break in exactly the same places as it did before: words can
//! break after a hyphen (`COCA-` / `COLA`), whitespace of every kind collapses to single spaces at
//! the break points, and a word longer than the line is cut (after its last hyphen when it has one).
//! Checked against Python in `tests/pickup_golden.rs`.

fn is_ws(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ')
}

/// Python's `\w`.
fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Python's `[^\d\W]`: a word character that is not a digit.
fn is_letter(c: char) -> bool {
    c.is_alphabetic() || c == '_'
}

/// Python's `[\w!"'&.,?]`.
fn is_word_punct(c: char) -> bool {
    is_word(c) || matches!(c, '!' | '"' | '\'' | '&' | '.' | ',' | '?')
}

/// `-{2,}` starting at `i` and followed by a word character: the length of the dash run, if so.
fn dash_run_before_word(t: &[char], i: usize) -> Option<usize> {
    let mut j = i;
    while j < t.len() && t[j] == '-' {
        j += 1;
    }
    (j - i >= 2 && j < t.len() && is_word(t[j])).then_some(j - i)
}

/// Splits the text into the chunks `textwrap` breaks lines between (words, runs of whitespace, and
/// the pieces of a hyphenated word).
fn chunks(t: &[char]) -> Vec<String> {
    let n = t.len();
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i < n {
        if is_ws(t[i]) {
            let mut j = i;
            while j < n && is_ws(t[j]) {
                j += 1;
            }
            out.push(t[i..j].iter().collect());
            i = j;
            continue;
        }
        // an em-dash between words: "word--word"
        if i > 0 && is_word_punct(t[i - 1]) {
            if let Some(run) = dash_run_before_word(t, i) {
                out.push(t[i..i + run].iter().collect());
                i += run;
                continue;
            }
        }
        // a word, possibly hyphenated: the shortest stretch that ends one of three ways
        let start = i;
        let mut e = i + 1;
        loop {
            // (a) a hyphen after two letters (or letter-hyphen-letter), with letters after it
            if e < n && t[e] == '-' {
                let behind = (e >= 2 && is_letter(t[e - 2]) && is_letter(t[e - 1]))
                    || (e >= 3 && is_letter(t[e - 3]) && t[e - 2] == '-' && is_letter(t[e - 1]));
                let p = e + 1;
                let ahead = p < n && is_letter(t[p]) && {
                    let q = if p + 1 < n && t[p + 1] == '-' { p + 2 } else { p + 1 };
                    q < n && is_letter(t[q])
                };
                if behind && ahead {
                    out.push(t[start..=e].iter().collect());
                    i = e + 1;
                    break;
                }
            }
            // (b) the end of the word
            if e >= n || is_ws(t[e]) {
                out.push(t[start..e].iter().collect());
                i = e;
                break;
            }
            // (c) just before an em-dash that sits between words
            if is_word_punct(t[e - 1]) && dash_run_before_word(t, e).is_some() {
                out.push(t[start..e].iter().collect());
                i = e;
                break;
            }
            e += 1;
        }
    }
    out
}

/// Tabs to the next multiple of 8 columns, then every whitespace character to a plain space.
fn munge(text: &str) -> Vec<char> {
    let mut out = Vec::with_capacity(text.len());
    let mut col = 0usize;
    for c in text.chars() {
        match c {
            '\t' => {
                let n = 8 - col % 8;
                out.extend(std::iter::repeat_n(' ', n));
                col += n;
            }
            '\n' | '\r' => {
                out.push(' ');
                col = 0;
            }
            c if is_ws(c) => {
                out.push(' ');
                col += 1;
            }
            c => {
                out.push(c);
                col += 1;
            }
        }
    }
    out
}

fn is_blank(s: &str) -> bool {
    s.chars().all(char::is_whitespace)
}

/// `textwrap.wrap(text, width)` (break long words, drop whitespace at the line edges, break on hyphens).
pub fn wrap(text: &str, width: usize) -> Vec<String> {
    let t = munge(text);
    let mut rev: Vec<Vec<char>> = chunks(&t).into_iter().map(|c| c.chars().collect()).collect();
    rev.reverse();
    let mut lines: Vec<String> = Vec::new();
    while !rev.is_empty() {
        let mut cur: Vec<Vec<char>> = Vec::new();
        let mut cur_len = 0usize;
        // whitespace at the start of a line (after the first) is dropped
        if !lines.is_empty() && rev.last().is_some_and(|c| is_blank(&c.iter().collect::<String>())) {
            rev.pop();
        }
        while let Some(last) = rev.last() {
            if cur_len + last.len() <= width {
                cur_len += last.len();
                cur.push(rev.pop().unwrap());
            } else {
                break;
            }
        }
        // a chunk longer than a whole line: break it
        if rev.last().is_some_and(|c| c.len() > width) {
            let space_left = if width < 1 { 1 } else { width - cur_len };
            let chunk = rev.pop().unwrap();
            let mut end = space_left;
            if chunk.len() > space_left {
                // break after the last hyphen that fits, but only if something other than hyphens is before it
                if let Some(h) = chunk[..space_left.min(chunk.len())].iter().rposition(|c| *c == '-') {
                    if h > 0 && chunk[..h].iter().any(|c| *c != '-') {
                        end = h + 1;
                    }
                }
            }
            let end = end.min(chunk.len());
            cur.push(chunk[..end].to_vec());
            rev.push(chunk[end..].to_vec());
            if rev.last().is_some_and(Vec::is_empty) {
                rev.pop();
            }
        }
        // trailing whitespace on the line is dropped
        if cur.last().is_some_and(|c| is_blank(&c.iter().collect::<String>())) {
            cur.pop();
        }
        if !cur.is_empty() {
            lines.push(cur.iter().flatten().collect());
        }
    }
    lines
}
