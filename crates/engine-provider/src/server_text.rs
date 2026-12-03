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
