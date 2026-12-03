//! The harness for `live_href_spelling.rs`: the servers, the raw client that plays "another
//! client", and what each server is expected to list.

#![allow(dead_code, unreachable_pub)]

pub mod proxy;
pub mod rig;
pub mod steps;

use core::fmt::Write as _;

use engine_core::dav_href::DavHref;

/// How a server writes a name in a listing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Listing {
    /// Stalwart: `+ = ! $ & ' * , ;` literal, the account's `@` as `%40`.
    Literal,
    /// SabreDAV and Nextcloud: every escape in lower-case hex.
    LowerHex,
    /// Fastmail: `= ! ' *` literal, the rest canonical.
    Fastmail,
    /// iCloud's and Google's calendars: `@ : ( )` escaped and `*` literal, the rest canonical.
    Apple,
}

pub struct Server {
    pub name: &'static str,
    /// The harness's `host:port`, which the proxy steps stand in front of; `None` for a server
    /// reached over TLS, where those steps are not run.
    pub addr: Option<String>,
    pub user: String,
    pub pass: String,
    /// Where the adapter connects.
    pub base: String,
    /// The origin of the homes, which the raw client sends to.
    pub origin: String,
    /// The calendar and address-book homes, as a request names them (with a literal `@`).
    pub cal_home: String,
    pub card_home: String,
    pub listing: Listing,
    /// Whether a deleted collection is really gone (Nextcloud keeps it in a trash).
    pub removes_collections: bool,
}

/// A scratch collection of ours, named the same on every server.
pub const COLLECTION: &str = "hrefspellinglive";
pub const DISPLAY: &str = "href spelling live";

/// The six awkward names (UIDs) and the id each is minted as (its resource name, canonical).
pub const NAMES: [(&str, &str); 6] = [
    ("plus+eq=", "plus%2Beq%3D"),
    ("at@colon:paren()", "at@colon:paren()"),
    ("café", "caf%C3%A9"),
    ("sp ace", "sp%20ace"),
    ("pct%", "pct%25"),
    ("q!$&'*,;", "q%21%24%26%27%2A%2C%3B"),
];

pub fn stalwart() -> Option<Server> {
    let addr = std::env::var("STALWART_HTTP_ADDR").ok()?;
    Some(Server {
        name: "stalwart",
        base: format!("http://{addr}"),
        origin: format!("http://{addr}"),
        addr: Some(addr),
        user: std::env::var("HREF_STALWART_USER").unwrap_or_else(|_| "carol@test.local".into()),
        pass: std::env::var("HREF_STALWART_PASS").unwrap_or_else(|_| "harness-carol-pw".into()),
        cal_home: "/dav/cal/carol@test.local/".into(),
        card_home: "/dav/card/carol@test.local/".into(),
        listing: Listing::Literal,
        removes_collections: true,
    })
}

pub fn sabredav() -> Option<Server> {
    let addr = std::env::var("SABREDAV_HTTP_ADDR").ok()?;
    Some(Server {
        name: "sabredav",
        base: format!("http://{addr}"),
        origin: format!("http://{addr}"),
        addr: Some(addr),
        user: std::env::var("SABREDAV_USER").unwrap_or_else(|_| "alice@test.local".into()),
        pass: std::env::var("SABREDAV_PASS").unwrap_or_else(|_| "sabredav-alice-pw".into()),
        cal_home: "/calendars/alice@test.local/".into(),
        card_home: "/addressbooks/alice@test.local/".into(),
        listing: Listing::LowerHex,
        removes_collections: true,
    })
}

pub fn nextcloud() -> Option<Server> {
    let addr = std::env::var("NEXTCLOUD_HTTP_ADDR").ok()?;
    Some(Server {
        name: "nextcloud",
        base: format!("http://{addr}/remote.php/dav/"),
        origin: format!("http://{addr}"),
        addr: Some(addr),
        user: std::env::var("NEXTCLOUD_USER").unwrap_or_else(|_| "alice".into()),
        pass: std::env::var("NEXTCLOUD_PASS").unwrap_or_else(|_| "nextcloud-alice-pw".into()),
        cal_home: "/remote.php/dav/calendars/alice/".into(),
        card_home: "/remote.php/dav/addressbooks/users/alice/".into(),
        listing: Listing::LowerHex,
        removes_collections: false,
    })
}

/// A cloud account, from the environment a wrapper sets: `HREF_<NAME>_USER` and `_PASS`, and for
/// the kind asked for `HREF_<NAME>_<CAL|CARD>_ORIGIN` and `_HOME`, the home's origin and path.
/// The adapter connects at the home's origin. `None` when any is unset.
pub fn cloud(name: &'static str, card: bool) -> Option<Server> {
    let var = |key: &str| std::env::var(format!("HREF_{}_{key}", name.to_ascii_uppercase())).ok();
    let kind = if card { "CARD" } else { "CAL" };
    let origin = var(&format!("{kind}_ORIGIN"))?;
    let home = var(&format!("{kind}_HOME"))?;
    Some(Server {
        name,
        addr: None,
        user: var("USER")?,
        pass: var("PASS")?,
        base: format!("{origin}/"),
        origin,
        cal_home: if card { String::new() } else { home.clone() },
        card_home: if card { home } else { String::new() },
        listing: match name {
            "fastmail" => Listing::Fastmail,
            _ => Listing::Apple,
        },
        removes_collections: true,
    })
}

impl Server {
    /// `base` with its origin replaced by `http://{addr}`: the same server behind a proxy.
    pub fn base_via(&self, addr: &str) -> String {
        self.base
            .replacen(&self.origin, &format!("http://{addr}"), 1)
    }

    /// The spelling this server lists `canonical` (a resource name) in.
    pub fn listed_name(&self, canonical: &str) -> String {
        match self.listing {
            Listing::Literal => [
                ("%2B", "+"),
                ("%3D", "="),
                ("%21", "!"),
                ("%24", "$"),
                ("%26", "&"),
                ("%27", "'"),
                ("%2A", "*"),
                ("%2C", ","),
                ("%3B", ";"),
            ]
            .iter()
            .fold(canonical.to_owned(), |name, (escaped, literal)| {
                name.replace(escaped, literal)
            }),
            Listing::LowerHex => lower_hex(canonical),
            Listing::Fastmail => [("%3D", "="), ("%21", "!"), ("%27", "'"), ("%2A", "*")]
                .iter()
                .fold(canonical.to_owned(), |name, (escaped, literal)| {
                    name.replace(escaped, literal)
                }),
            Listing::Apple => canonical
                .replace('@', "%40")
                .replace(':', "%3A")
                .replace('(', "%28")
                .replace(')', "%29")
                .replace("%2A", "*"),
        }
    }

    /// The collection path a request names, with a literal `@`.
    pub fn collection(&self, card: bool) -> String {
        format!(
            "{}{COLLECTION}/",
            if card {
                &self.card_home
            } else {
                &self.cal_home
            }
        )
    }

    /// The collection as the server lists it.
    pub fn listed_collection(&self, card: bool) -> String {
        match self.listing {
            Listing::Literal => self.collection(card).replace('@', "%40"),
            Listing::LowerHex | Listing::Fastmail | Listing::Apple => self.collection(card),
        }
    }
}

/// `text` with the hex digits of every `%XX` in lower case.
pub fn lower_hex(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::new();
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] == b'%' && at + 2 < bytes.len() {
            out.push('%');
            out.push_str(&text[at + 1..at + 3].to_ascii_lowercase());
            at += 3;
        } else {
            out.push(char::from(bytes[at]));
            at += 1;
        }
    }
    out
}

/// `text` with every byte but `unreserved` escaped, in lower-case hex: a third spelling no server
/// lists a name in unless it is plain.
pub fn strict_lower(text: &str) -> String {
    let mut out = String::new();
    let mut at = 0;
    let bytes = text.as_bytes();
    while at < bytes.len() {
        let byte = bytes[at];
        if byte == b'%' && at + 2 < bytes.len() {
            out.push_str(&text[at..at + 3].to_ascii_lowercase());
            at += 3;
        } else if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~' | b'/') {
            out.push(char::from(byte));
            at += 1;
        } else {
            let _ = write!(out, "%{byte:02x}");
            at += 1;
        }
    }
    out
}

/// The canonical spelling of a path the way the engine writes it.
pub fn canonical(path: &str) -> String {
    DavHref::respell(path).expect("a path that reads")
}

/// Another client: raw requests with the spelling the caller chooses.
pub struct Raw {
    client: reqwest::Client,
    origin: String,
    user: String,
    pass: String,
}

pub struct Answer {
    pub status: u16,
    pub body: String,
    pub etag: Option<String>,
}

impl Raw {
    pub fn new(server: &Server) -> Self {
        // The same ring-backed provider every adapter builds its client on.
        let _ = rustls::crypto::ring::default_provider().install_default();
        Self {
            client: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .expect("client"),
            origin: server.origin.clone(),
            user: server.user.clone(),
            pass: server.pass.clone(),
        }
    }

    pub async fn send(
        &self,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: &str,
    ) -> Answer {
        let method = reqwest::Method::from_bytes(method.as_bytes()).expect("method");
        let mut request = self
            .client
            .request(method, format!("{}{path}", self.origin))
            .basic_auth(&self.user, Some(&self.pass))
            .body(body.to_owned());
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let response = request.send().await.expect("a raw request");
        let status = response.status().as_u16();
        let etag = response
            .headers()
            .get("etag")
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        Answer {
            status,
            body: response.text().await.unwrap_or_default(),
            etag,
        }
    }

    /// The members of a collection as the server lists them (raw `href`s, XML-unescaped).
    pub async fn listing(&self, collection: &str) -> Vec<String> {
        let answer = self
            .send(
                "PROPFIND",
                collection,
                &[("Depth", "1"), ("Content-Type", "application/xml")],
                "<?xml version=\"1.0\"?><d:propfind xmlns:d=\"DAV:\"><d:prop><d:getetag/></d:prop></d:propfind>",
            )
            .await;
        assert_eq!(answer.status, 207, "listing {collection}");
        hrefs(&answer.body)
            .into_iter()
            .filter(|href| !href.ends_with('/'))
            .collect()
    }

    /// A `sync-collection` report with `token`, whole.
    pub async fn sync(&self, collection: &str, token: &str) -> Answer {
        self.send(
            "REPORT",
            collection,
            &[("Depth", "1"), ("Content-Type", "application/xml")],
            &format!(
                "<?xml version=\"1.0\"?><d:sync-collection xmlns:d=\"DAV:\"><d:sync-token>{token}</d:sync-token><d:sync-level>1</d:sync-level><d:prop><d:getetag/></d:prop></d:sync-collection>"
            ),
        )
        .await
    }
}

/// The text of every opening `<tag>` (any prefix) in `body`, XML-unescaped.
fn elements(body: &str, tag: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = body;
    let open = format!("{tag}>");
    while let Some(at) = rest.find(&open) {
        let tail = &rest[at + open.len()..];
        let closing = rest[..at]
            .rfind('<')
            .is_some_and(|lt| rest[lt + 1..].starts_with('/'));
        let Some(end) = tail.find('<') else { break };
        if !closing && !tail[..end].is_empty() {
            out.push(
                tail[..end]
                    .replace("&amp;", "&")
                    .replace("&apos;", "'")
                    .replace("&quot;", "\"")
                    .replace("&lt;", "<")
                    .replace("&gt;", ">"),
            );
        }
        rest = &tail[end..];
    }
    out
}

/// Every `<href>` text in `body`, XML-unescaped.
pub fn hrefs(body: &str) -> Vec<String> {
    elements(body, "href")
}

/// The `sync-token` of a multistatus.
pub fn sync_token(body: &str) -> String {
    elements(body, "sync-token").pop().expect("a sync-token")
}
