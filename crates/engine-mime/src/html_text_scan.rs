//! The byte-level scanning of [`html_to_text`](super::html_to_text): tags, comments, raw text and
//! entities. Every scan moves forward from where the last one stopped, so a document is read once
//! whatever it holds: a scan that searched the rest of the document per construct would make a
//! message of many small comments or `<title>`s cost the square of its length.

/// A tag: its name in lowercase, whether it closes, and where it ends (after its `>`).
pub(super) struct Tag {
    pub(super) name: String,
    pub(super) close: bool,
    pub(super) end: usize,
}

fn is_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | b'\r' | b'\x0c')
}

/// The first position at or after `from` whose byte is not `skip`, or the end.
fn past(bytes: &[u8], from: usize, skip: impl Fn(u8) -> bool) -> usize {
    bytes[from..]
        .iter()
        .position(|&byte| !skip(byte))
        .map_or(bytes.len(), |at| from + at)
}

impl Tag {
    /// The tag at `start` (a `<`), or `None` where no name follows, which a parser reads as text.
    ///
    /// The name runs to white space, `/` or `>` (`<o:p>` is `o:p`). The tag ends at the first `>`
    /// outside an attribute value; a quote opens a value only as the first character after `=`,
    /// so `<a href=it's>` and `<td nowrap">` end at their `>`, as a parser reads them.
    pub(super) fn read(html: &str, start: usize) -> Option<Self> {
        let bytes = html.as_bytes();
        let close = bytes.get(start + 1) == Some(&b'/');
        let name_start = start + 1 + usize::from(close);
        if !bytes.get(name_start)?.is_ascii_alphabetic() {
            return None;
        }
        let name_end = past(bytes, name_start, |byte| {
            !is_space(byte) && byte != b'/' && byte != b'>'
        });
        let name = html[name_start..name_end].to_ascii_lowercase();
        let mut pos = name_end;
        let end = loop {
            pos = past(bytes, pos, |byte| is_space(byte) || byte == b'/');
            match bytes.get(pos) {
                None => break bytes.len(),
                Some(b'>') => break pos + 1,
                Some(_) => {}
            }
            // An attribute's name: its first character whatever it is, then up to white space,
            // `/`, `>` or `=`.
            pos = past(bytes, pos + 1, |byte| {
                !is_space(byte) && !matches!(byte, b'/' | b'>' | b'=')
            });
            pos = past(bytes, pos, is_space);
            if bytes.get(pos) != Some(&b'=') {
                continue;
            }
            pos = past(bytes, pos + 1, is_space);
            match bytes.get(pos) {
                Some(&quote @ (b'"' | b'\'')) => {
                    pos = bytes[pos + 1..]
                        .iter()
                        .position(|&byte| byte == quote)
                        .map_or(bytes.len(), |at| pos + 1 + at + 1);
                }
                Some(b'>') | None => {}
                Some(_) => pos = past(bytes, pos, |byte| !is_space(byte) && byte != b'>'),
            }
        };
        Some(Self { name, close, end })
    }
}

/// Where a comment, a `<!…>` declaration or a `<?…>` instruction at `start` ends, if one is there.
/// A comment ends at `-->` or `--!>`, or at once as `<!-->` or `<!--->`; an unclosed one runs to
/// the end.
pub(super) fn skipped(html: &str, start: usize) -> Option<usize> {
    let bytes = html.as_bytes();
    let rest = &bytes[start..];
    if rest.starts_with(b"<!--") {
        let body = start + 4;
        if bytes[body..].starts_with(b">") {
            return Some(body + 1);
        }
        if bytes[body..].starts_with(b"->") {
            return Some(body + 2);
        }
        let mut at = body;
        while let Some(found) = bytes[at..].iter().position(|&byte| byte == b'>') {
            let gt = at + found;
            let before = &bytes[body..gt];
            if before.ends_with(b"--") || before.ends_with(b"--!") {
                return Some(gt + 1);
            }
            at = gt + 1;
        }
        return Some(bytes.len());
    }
    if rest.starts_with(b"<!") || rest.starts_with(b"<?") {
        return Some(
            rest.iter()
                .position(|&byte| byte == b'>')
                .map_or(bytes.len(), |at| start + at + 1),
        );
    }
    None
}

/// Whether `name` starts at `at`, in any case, followed by white space, `/`, `>` or the end: the
/// end tag `</style-x>` names another element.
fn names(bytes: &[u8], at: usize, name: &str) -> bool {
    bytes
        .get(at..at + name.len())
        .is_some_and(|word| word.eq_ignore_ascii_case(name.as_bytes()))
        && bytes
            .get(at + name.len())
            .is_none_or(|&byte| is_space(byte) || byte == b'/' || byte == b'>')
}

/// Where the raw text of `name` (`script`, `style`, `title`), starting at `from`, ends: after its
/// end tag, or at the end.
///
/// A script follows the parser's escaping: after `<!--` a `<script>` opens an inner one, whose
/// `</script>` ends the inner one only, until `-->`.
pub(super) fn raw_end(html: &str, from: usize, name: &str) -> usize {
    let bytes = html.as_bytes();
    let script = name == "script";
    let (mut escaped, mut inner) = (false, false);
    let mut at = from;
    while let Some(found) = bytes[at..]
        .iter()
        .position(|&byte| byte == b'<' || (script && byte == b'-'))
    {
        let i = at + found;
        at = i + 1;
        if bytes[i] == b'-' {
            if escaped && bytes[i..].starts_with(b"-->") {
                (escaped, inner) = (false, false);
                at = i + 3;
            }
            continue;
        }
        if script && !escaped && bytes[i..].starts_with(b"<!--") {
            escaped = true;
            at = i + 4;
        } else if bytes.get(i + 1) == Some(&b'/') && names(bytes, i + 2, name) {
            if !inner {
                return Tag::read(html, i).map_or(bytes.len(), |tag| tag.end);
            }
            inner = false;
            at = i + 2 + name.len();
        } else if escaped && !inner && names(bytes, i + 1, "script") {
            inner = true;
            at = i + 1 + name.len();
        }
    }
    bytes.len()
}

/// The longest entity read as one (`&CounterClockwiseContourIntegral;` is 33 bytes).
const ENTITY: usize = 40;

/// The entity token at `start` (a `&`): through its `;` where one closes a name or number soon
/// enough, else the `&` alone.
pub(super) fn entity(html: &str, start: usize) -> &str {
    let bytes = html.as_bytes();
    let end = bytes[start + 1..]
        .iter()
        .take(ENTITY)
        .position(|byte| !byte.is_ascii_alphanumeric() && *byte != b'#')
        .map(|at| start + 1 + at);
    match end {
        Some(semicolon) if bytes[semicolon] == b';' && semicolon > start + 1 => {
            &html[start..=semicolon]
        }
        _ => &html[start..=start],
    }
}
