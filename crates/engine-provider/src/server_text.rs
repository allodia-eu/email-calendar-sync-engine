//! [`ServerText`]: what a server wrote in an error reply, kept for a host that asks for it and
//! shown nowhere.

/// Text a server sent in an error reply: a JSON or XML error document, an HTML page, anything.
///
/// It may echo what the request carried (a subject, an address, a name), and the engine never
/// logs or shows content, so it appears in no `Display` and its `Debug` shows only its length.
/// A host that deliberately wants it reads it with [`as_str`](Self::as_str), knowing what it may
/// hold. What a refusal says without it is [`FailureCause`](crate::FailureCause).
///
/// # Examples
///
/// ```
/// use engine_provider::ServerText;
///
/// let body = ServerText::from("no folder called Payroll");
/// assert_eq!(format!("{body:?}"), "ServerText(24 bytes)");
/// assert_eq!(body.as_str(), "no folder called Payroll");
/// ```
#[derive(Clone, PartialEq, Eq, Default)]
pub struct ServerText(String);

impl ServerText {
    /// The text as the server sent it, which may contain content the request carried.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<String> for ServerText {
    fn from(text: String) -> Self {
        Self(text)
    }
}

impl From<&str> for ServerText {
    fn from(text: &str) -> Self {
        Self(text.to_owned())
    }
}

impl core::fmt::Debug for ServerText {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "ServerText({} bytes)", self.0.len())
    }
}

/// A failure to read JSON, without the text it failed on.
///
/// A typed read says what it refused: `invalid type: string "alice@example.com", expected u32`.
/// That is the server's content, so it is never shown. This keeps what the position and the
/// kind of failure say, in `Display` and in `Debug`, and has no `source`.
///
/// # Examples
///
/// ```
/// use engine_provider::JsonFault;
///
/// let refused = serde_json::from_str::<u32>("\"alice@example.com\"").unwrap_err();
/// let fault = JsonFault::from(refused);
/// assert!(!fault.to_string().contains("alice"));
/// assert!(!format!("{fault:?}").contains("alice"));
/// ```
#[derive(Clone, PartialEq, Eq)]
pub struct JsonFault {
    category: &'static str,
    line: usize,
    column: usize,
}

impl From<serde_json::Error> for JsonFault {
    fn from(error: serde_json::Error) -> Self {
        use serde_json::error::Category;
        Self {
            category: match error.classify() {
                Category::Io => "io",
                Category::Syntax => "syntax",
                Category::Data => "data of the wrong shape",
                Category::Eof => "unexpected end",
            },
            line: error.line(),
            column: error.column(),
        }
    }
}

impl core::fmt::Display for JsonFault {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(
            f,
            "{} at line {} column {}",
            self.category, self.line, self.column
        )
    }
}

impl core::fmt::Debug for JsonFault {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "JsonFault({self})")
    }
}

impl std::error::Error for JsonFault {}
