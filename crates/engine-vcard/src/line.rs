//! Content lines (RFC 6350 §3.3): unfolding, splitting one into group, name, parameters and
//! value, and folding one for the wire.

/// The lines of `raw`, unfolded (RFC 6350 §3.2): a line that starts with a space or a tab
/// continues the one before it. Empty lines are dropped.
pub(crate) fn unfold(raw: &str) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for line in raw.replace("\r\n", "\n").split('\n') {
        if (line.starts_with(' ') || line.starts_with('\t'))
            && let Some(previous) = lines.last_mut()
        {
            previous.push_str(&line[1..]);
        } else if !line.is_empty() {
            lines.push(line.to_owned());
        }
    }
    lines
}

/// Folds `line` into chunks of at most 75 octets (RFC 6350 §3.2), never inside a character,
/// each continuation starting with one space.
pub(crate) fn fold(line: &str) -> String {
    const LIMIT: usize = 75;
    if line.len() <= LIMIT {
        return line.to_owned();
    }
    let mut out = String::with_capacity(line.len() + line.len() / LIMIT * 3);
    let mut width = 0;
    for ch in line.chars() {
        let size = ch.len_utf8();
        if width + size > LIMIT {
            out.push_str("\r\n ");
            // The space the continuation starts with counts towards its 75 octets.
            width = 1;
        }
        out.push(ch);
        width += size;
    }
    out
}

/// One content line, split.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Line {
    /// The group (`item1` in `item1.EMAIL`), when the line has one.
    pub(crate) group: Option<String>,
    /// The property name, upper-cased.
    pub(crate) name: String,
    /// The parameters, in order.
    pub(crate) params: Params,
    /// The value, still escaped.
    pub(crate) value: String,
}

impl Line {
    /// Splits `line` at the first `:` outside a quoted parameter value (RFC 6350 §3.3), or
    /// `None` for a line with no value.
    pub(crate) fn parse(line: &str) -> Option<Self> {
        let colon = outside_quotes(line, ':').next()?;
        let head = &line[..colon];
        let mut parts = split_outside_quotes(head, ';').into_iter();
        let qualified = parts.next()?;
        let qualified = qualified.trim();
        let (group, name) = match qualified.rsplit_once('.') {
            Some((group, name)) => (Some(group.to_owned()), name),
            None => (None, qualified),
        };
        if name.is_empty() {
            return None;
        }
        Some(Self {
            group,
            name: name.to_ascii_uppercase(),
            params: Params(parts.map(|part| param(&part)).collect()),
            value: line[colon + 1..].to_owned(),
        })
    }
}

/// The `TYPE` words RFC 6350 and RFC 2426 define, for reading a list quoted whole.
const KNOWN_TYPES: &[&str] = &[
    "home",
    "work",
    "voice",
    "cell",
    "fax",
    "pager",
    "video",
    "text",
    "textphone",
    "msg",
    "main-number",
    "pref",
    "internet",
    "x400",
    "dom",
    "intl",
    "postal",
    "parcel",
    "bbs",
    "car",
    "isdn",
    "modem",
    "pcs",
];

/// A line's parameters: each name upper-cased, with its values unquoted and decoded.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Params(pub(crate) Vec<(String, Vec<String>)>);

impl Params {
    /// The first value of the parameter `name`.
    pub(crate) fn get<'a>(&'a self, name: &'a str) -> Option<&'a str> {
        self.values(name).next()
    }

    /// Every value of every parameter `name`.
    pub(crate) fn values<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a str> + 'a {
        self.0
            .iter()
            .filter(move |(key, _)| key == name)
            .flat_map(|(_, values)| values.iter().map(String::as_str))
    }

    /// The `TYPE` values, lower-cased, with the bare parameters of vCard 2.1 (`TEL;WORK;CELL`)
    /// read as the types they are, and a list quoted whole (`TYPE="voice,home"`, RFC 6350's own
    /// example) read as its values.
    ///
    /// A quoted value is one value (`encode_param` quotes a context that holds a `,`), unless
    /// every item of it is a type word of the vCard versions, which is RFC 6350's own list form.
    pub(crate) fn types(&self) -> impl Iterator<Item = String> + '_ {
        self.values("TYPE")
            .flat_map(|value| {
                let words: Vec<&str> = value.split(',').collect();
                if words
                    .iter()
                    .all(|word| KNOWN_TYPES.contains(&word.to_ascii_lowercase().as_str()))
                {
                    words
                } else {
                    vec![value]
                }
            })
            .chain(self.values(""))
            .filter(|value| !value.is_empty())
            .map(str::to_ascii_lowercase)
    }

    /// Every value of a list parameter `name`, whether its values are quoted one by one or
    /// the list is quoted whole (RFC 6350 §5.9: `SORT-AS="Harten,Rene"`).
    pub(crate) fn list<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a str> + 'a {
        self.values(name).flat_map(|value| value.split(','))
    }
}

/// One `NAME=value,value` parameter; a bare `WORK` (vCard 2.1) is stored under the empty name.
fn param(text: &str) -> (String, Vec<String>) {
    let Some((name, values)) = text.split_once('=') else {
        return (String::new(), vec![text.trim().to_owned()]);
    };
    let values = split_outside_quotes(values, ',')
        .into_iter()
        .map(|value| decode_param(value.trim().trim_matches('"')))
        .collect();
    (name.trim().to_ascii_uppercase(), values)
}

/// RFC 6868 caret decoding: `^n` is a newline, `^'` a double quote, `^^` a caret.
fn decode_param(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(ch) = chars.next() {
        if ch != '^' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('n' | 'N') => out.push('\n'),
            Some('\'') => out.push('"'),
            // `^^`, and a lone caret at the end.
            Some('^') | None => out.push('^'),
            Some(other) => {
                out.push('^');
                out.push(other);
            }
        }
    }
    out
}

/// A parameter value as written: caret-encoded (RFC 6868), and quoted where it holds a
/// character that would end it (`,`, `;`, `:`).
pub(crate) fn encode_param(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.replace("\r\n", "\n").replace('\r', "\n").chars() {
        match ch {
            '^' => out.push_str("^^"),
            '\n' => out.push_str("^n"),
            '"' => out.push_str("^'"),
            other => out.push(other),
        }
    }
    if out.contains([',', ';', ':']) {
        format!("\"{out}\"")
    } else {
        out
    }
}

/// The byte offsets of `separator` in `text` outside double quotes.
fn outside_quotes(text: &str, separator: char) -> impl Iterator<Item = usize> + '_ {
    let mut quoted = false;
    text.char_indices().filter_map(move |(at, ch)| {
        if ch == '"' {
            quoted = !quoted;
        }
        (ch == separator && !quoted).then_some(at)
    })
}

fn split_outside_quotes(text: &str, separator: char) -> Vec<String> {
    let mut parts = Vec::new();
    let mut start = 0;
    for at in outside_quotes(text, separator) {
        parts.push(text[start..at].to_owned());
        start = at + separator.len_utf8();
    }
    parts.push(text[start..].to_owned());
    parts
}

#[cfg(test)]
#[path = "line_tests.rs"]
mod tests;
