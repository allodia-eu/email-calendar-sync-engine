//! What a session may ask for: the extensions the server **advertised**, the ones it
//! **confirmed** in `ENABLE`, and the ones IMAP4rev2 supplies without either.
//!
//! IMAP4rev2 (RFC 9051) is largely IMAP4rev1 with a set of previously separate extensions
//! folded into the base protocol, so a rev2 session has them whether or not the server
//! names them in `CAPABILITY` — the client can turn one thing on and confidently rely on
//! all of them. [`Extension::folded_into_rev2`] is that list, taken from RFC 9051
//! Appendix E items 2–3, and nothing else in this crate second-guesses it.
//!
//! Two distinctions this module exists to keep straight, because collapsing either is a
//! bug that only shows up on some servers:
//!
//! - **Advertised is not enabled.** A server that supports both revisions announces `IMAP4rev2` in
//!   its greeting and then behaves as rev1 until the client sends `ENABLE IMAP4rev2` and it answers
//!   `* ENABLED IMAP4rev2` (RFC 9051 §6.3.1). Reading the capability as the session's dialect makes
//!   the client decode UTF-8 names that are still arriving as modified UTF-7.
//! - **Folded in is not the same as will arrive.** rev2 folds in SPECIAL-USE's *mailbox attributes*
//!   (Appendix E item 2) and makes them base attributes of every `LIST` response (§7.3.1), which
//!   reads like a rev2 session never has to ask for them. A rev2 server that also advertises RFC
//!   6154 may keep RFC 6154's rule anyway — Dovecot's rev2 does, and strips every role from an
//!   extended `LIST` that did not ask. So what a session may *use* and what it must still *request*
//!   are two questions, answered by [`Negotiated::has`] and
//!   [`Negotiated::must_request_special_use`] respectively. Neither is a question about the
//!   dialect.

use std::collections::BTreeSet;

/// The `ENABLE` argument that switches a dual-revision server into IMAP4rev2 behaviour,
/// and the capability that advertises it.
const IMAP4REV2: &str = "IMAP4rev2";

/// An optional IMAP extension this client uses.
///
/// Deliberately only the ones the client acts on: an entry here for one it never uses is a
/// claim about a server nobody checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Extension {
    /// `IDLE` (RFC 2177) — a standing connection can be pushed change notifications.
    Idle,
    /// `LIST-STATUS` (RFC 5819) — a folder list can carry its unread counts.
    ListStatus,
    /// `SPECIAL-USE` (RFC 6154) — `LIST` can be asked for the role attributes.
    SpecialUse,
    /// `CREATE-SPECIAL-USE` (RFC 6154 §3) — a `CREATE` can give the new folder a role with a
    /// `USE` parameter. Apart from `SPECIAL-USE`: a server may list roles and let no client set
    /// one.
    CreateSpecialUse,
    /// `QRESYNC` (RFC 7162) — a mailbox delta can reconcile flags and expunges.
    Qresync,
    /// `NAMESPACE` (RFC 2342) — the server says which part of the mailbox tree is the
    /// credential's own and which is someone else's.
    Namespace,
    /// `ACL` (RFC 4314) — the server can say what the credential may do in a mailbox
    /// (`MYRIGHTS`), and is how one user grants another access at all.
    Acl,
    /// `LIST-MYRIGHTS` (RFC 8440) — a folder list can carry those rights, as `LIST-STATUS`
    /// carries the unread counts.
    ListMyrights,
    /// `UIDONLY` (RFC 9586) — messages are addressed by UID alone. Yahoo documents its
    /// default mode as showing a folder above `MESSAGELIMIT` only in part, and UID mode as the
    /// whole of it.
    UidOnly,
    /// `PARTIAL` (RFC 9394) — a `FETCH` can ask for the first `n` messages of a set, which
    /// pages a mailbox by message count rather than by UID.
    Partial,
    /// `CONDSTORE` (RFC 7162) — a message carries a mod-sequence, and a `FETCH` can ask for
    /// only the messages changed since one. Unlike `QRESYNC` it needs no `ENABLE`: a
    /// `SELECT (CONDSTORE)` or a `CHANGEDSINCE` modifier turns it on (RFC 7162 §3.1).
    Condstore,
    /// `X-GM-EXT-1` — Gmail's: every message carries its Gmail id (`X-GM-MSGID`), its
    /// conversation (`X-GM-THRID`) and its labels (`X-GM-LABELS`), the same in every folder it
    /// appears in, and `X-GM-RAW` searches with Gmail's own syntax.
    XGmExt1,
    /// `XYMHIGHESTMODSEQ` — Yahoo's: `SELECT` and `STATUS` report a per-folder
    /// `HIGHESTMODSEQ` without CONDSTORE, and it moves on every change to the folder (an
    /// arrival, a flag, a removal). So an unchanged value means an unchanged folder.
    XymHighestModseq,
    /// `SORT` (RFC 5256) — a `UID SORT` returns the matching messages in a requested order.
    Sort,
    /// `ESORT` (RFC 5267) — `SORT` takes `RETURN (…)` options, so its answer is one
    /// `* ESEARCH … ALL <sequence-set>` line. Needs no `ENABLE`.
    Esort,
    /// `ESEARCH` (RFC 4731) — the extended search answer, and `RETURN` options on `SEARCH`.
    /// IMAP4rev2 folds it in (RFC 9051 Appendix E item 3).
    Esearch,
    /// `LITERAL+` (RFC 7888 §3) — a literal may be sent as `{n+}`, so a command carrying one is a
    /// single write the server never answers with a continuation request.
    LiteralPlus,
    /// `LITERAL-` (RFC 7888 §4) — as `LITERAL+`, for literals of at most 4096 bytes. IMAP4rev2
    /// folds it in (Appendix E item 3).
    LiteralMinus,
    /// `MOVE` (RFC 6851): `UID MOVE`. A move is sent without asking this first, so it is here for
    /// a host to read. IMAP4rev2 folds it in (Appendix E item 2).
    Move,
    /// `UIDPLUS` (RFC 4315): `UID EXPUNGE`, which removes the named messages and no others.
    /// IMAP4rev2 folds it in (Appendix E item 2).
    UidPlus,
}

impl Extension {
    /// Every extension, in declaration order — what the `ENABLE` argument list and the
    /// connect trace iterate, so a new one cannot be added here and forgotten there.
    pub(crate) const ALL: [Self; 20] = [
        Self::Idle,
        Self::ListStatus,
        Self::SpecialUse,
        Self::CreateSpecialUse,
        Self::Qresync,
        Self::Namespace,
        Self::Acl,
        Self::ListMyrights,
        Self::UidOnly,
        Self::Partial,
        Self::Condstore,
        Self::XGmExt1,
        Self::XymHighestModseq,
        Self::Sort,
        Self::Esort,
        Self::Esearch,
        Self::LiteralPlus,
        Self::LiteralMinus,
        Self::Move,
        Self::UidPlus,
    ];

    /// The capability atom a server advertises this under.
    pub(crate) const fn atom(self) -> &'static str {
        match self {
            Self::Idle => "IDLE",
            Self::ListStatus => "LIST-STATUS",
            Self::SpecialUse => "SPECIAL-USE",
            Self::CreateSpecialUse => "CREATE-SPECIAL-USE",
            Self::Qresync => "QRESYNC",
            Self::Namespace => "NAMESPACE",
            Self::Acl => "ACL",
            Self::ListMyrights => "LIST-MYRIGHTS",
            Self::UidOnly => "UIDONLY",
            Self::Partial => "PARTIAL",
            Self::Condstore => "CONDSTORE",
            Self::XGmExt1 => "X-GM-EXT-1",
            Self::XymHighestModseq => "XYMHIGHESTMODSEQ",
            Self::Sort => "SORT",
            Self::Esort => "ESORT",
            Self::Esearch => "ESEARCH",
            Self::LiteralPlus => "LITERAL+",
            Self::LiteralMinus => "LITERAL-",
            Self::Move => "MOVE",
            Self::UidPlus => "UIDPLUS",
        }
    }

    /// Whether IMAP4rev2 folds this into the base protocol (RFC 9051 Appendix E items
    /// 2–3), so a rev2 session has it without the server advertising it separately.
    ///
    /// `QRESYNC` is **not** folded in — rev2 took only its `CLOSED` response code (item 9),
    /// leaving the extension itself to RFC 7162 and to its own `ENABLE`. Nor are `ACL` and
    /// `LIST-MYRIGHTS`, which Appendix E does not mention; `NAMESPACE` is, in item 2. Nor is
    /// `CREATE-SPECIAL-USE`: item 2 folds in only "the list of new mailbox attributes from
    /// SPECIAL-USE", and rev2's `CREATE` takes no parameters (§9, `create`).
    pub(crate) const fn folded_into_rev2(self) -> bool {
        match self {
            Self::Idle
            | Self::ListStatus
            | Self::SpecialUse
            | Self::Namespace
            | Self::Esearch
            | Self::LiteralMinus
            | Self::Move
            | Self::UidPlus => true,
            Self::CreateSpecialUse
            | Self::Qresync
            | Self::Acl
            | Self::ListMyrights
            | Self::UidOnly
            | Self::Partial
            | Self::Condstore
            | Self::XGmExt1
            | Self::XymHighestModseq
            | Self::Sort
            | Self::Esort
            | Self::LiteralPlus => false,
        }
    }

    /// Whether the client must `ENABLE` this before the server's behaviour changes
    /// (RFC 5161). Most extensions only add commands or response data and need no
    /// announcement; one changes what the server sends unbidden, and so does the dialect.
    pub(crate) const fn needs_enable(self) -> bool {
        match self {
            Self::Qresync | Self::UidOnly => true,
            Self::Idle
            | Self::ListStatus
            | Self::SpecialUse
            | Self::CreateSpecialUse
            | Self::Namespace
            | Self::Acl
            | Self::ListMyrights
            | Self::Partial
            | Self::Condstore
            | Self::XGmExt1
            | Self::XymHighestModseq
            | Self::Sort
            | Self::Esort
            | Self::Esearch
            | Self::LiteralPlus
            | Self::LiteralMinus
            | Self::Move
            | Self::UidPlus => false,
        }
    }
}

/// How a command may carry a string a quoted string cannot hold (RFC 7888).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Literals {
    /// `LITERAL+`: a `{n+}` literal of any length.
    Plus,
    /// `LITERAL-`: a `{n+}` literal of at most [`Literals::MINUS_MAX`] bytes.
    Minus,
}

impl Literals {
    /// The longest literal `LITERAL-` allows (RFC 7888 §4).
    pub(crate) const MINUS_MAX: usize = 4096;
}

/// The dialect and extension set of one authenticated session.
#[derive(Debug, Default, Clone)]
pub(crate) struct Negotiated {
    /// Capability atoms from the post-auth `CAPABILITY`, lowercased for comparison.
    advertised: BTreeSet<String>,
    /// Atoms the server confirmed in an `* ENABLED` response, lowercased. A bare
    /// `* ENABLED` enables nothing (RFC 5161 §3.1), which this represents as an empty set
    /// rather than as success.
    enabled: BTreeSet<String>,
}

impl Negotiated {
    /// The largest message, in bytes, the server takes for any mailbox: `APPENDLIMIT=<n>`
    /// (RFC 7889 §2). A bare `APPENDLIMIT` means the limit differs per mailbox and is asked
    /// through `STATUS`, so it states none here.
    #[cfg(feature = "import")]
    pub(crate) fn append_limit(&self) -> Option<u64> {
        self.advertised
            .iter()
            .find_map(|atom| atom.strip_prefix("appendlimit=")?.parse().ok())
    }

    /// Records what the server advertised. Any previously confirmed `ENABLE` is dropped:
    /// a fresh capability list belongs to a fresh session (a STARTTLS upgrade, a re-dial).
    pub(crate) fn from_capabilities(capabilities: &[String]) -> Self {
        Self {
            advertised: capabilities.iter().map(|c| c.to_lowercase()).collect(),
            enabled: BTreeSet::new(),
        }
    }

    /// Whether the server named `atom` in `CAPABILITY`.
    fn advertises(&self, atom: &str) -> bool {
        self.advertised.contains(&atom.to_lowercase())
    }

    /// The arguments for a single `ENABLE`, in the order they are sent: the dialect first,
    /// then every extension that needs enabling and was advertised. Empty when there is
    /// nothing to enable, in which case no `ENABLE` is issued at all.
    pub(crate) fn enable_arguments(&self) -> Vec<&'static str> {
        let mut arguments = Vec::new();
        if self.advertises(IMAP4REV2) {
            arguments.push(IMAP4REV2);
        }
        arguments.extend(
            Extension::ALL
                .into_iter()
                .filter(|ext| ext.needs_enable() && self.advertises(ext.atom()))
                .map(Extension::atom),
        );
        arguments
    }

    /// Records what an `* ENABLED` response confirmed. Only these take effect: a server may
    /// answer `OK` while enabling a subset, or nothing at all.
    pub(crate) fn confirm_enabled(&mut self, enabled: &[String]) {
        self.enabled
            .extend(enabled.iter().map(|atom| atom.to_lowercase()));
    }

    /// Whether this session is speaking IMAP4rev2 — **confirmed**, never merely offered.
    pub(crate) fn rev2(&self) -> bool {
        self.enabled.contains(&IMAP4REV2.to_lowercase())
    }

    /// Whether this session may use `ext`: the server advertised it, or rev2 folded it in.
    ///
    /// An extension that [`needs_enable`](Extension::needs_enable) must also have been
    /// confirmed, since advertising it changes nothing on its own.
    pub(crate) fn has(&self, ext: Extension) -> bool {
        if ext.needs_enable() {
            return self.enabled.contains(&ext.atom().to_lowercase());
        }
        self.advertises(ext.atom()) || (self.rev2() && ext.folded_into_rev2())
    }

    /// The most messages one command may touch (RFC 9738 `MESSAGELIMIT=<n>`), if the server
    /// stated a limit.
    pub(crate) fn message_limit(&self) -> Option<usize> {
        self.advertised
            .iter()
            .find_map(|atom| atom.strip_prefix("messagelimit=")?.parse().ok())
    }

    /// `requested` UIDs per `FETCH` (`0` for no cap), lowered to the server's message limit
    /// where it states one, since a server may refuse a set naming more.
    pub(crate) fn within_message_limit(&self, requested: usize) -> usize {
        match self.message_limit() {
            Some(limit) if limit > 0 && (requested == 0 || requested > limit) => limit,
            _ => requested,
        }
    }

    /// What a server-side mail search needs: `SORT` with `ESORT` and `ESEARCH`, and a
    /// non-synchronizing literal. `None` when any is missing; else the literal form to use
    /// (`LITERAL+` where both are offered, since it has no length limit).
    pub(crate) fn mail_search(&self) -> Option<Literals> {
        let sorted =
            self.has(Extension::Sort) && self.has(Extension::Esort) && self.has(Extension::Esearch);
        if !sorted {
            return None;
        }
        if self.has(Extension::LiteralPlus) {
            Some(Literals::Plus)
        } else {
            self.has(Extension::LiteralMinus).then_some(Literals::Minus)
        }
    }

    /// Whether a `LIST` has to ask for the SPECIAL-USE attributes with a return option.
    ///
    /// Gated on what the server **advertised**, not on the dialect and not on
    /// [`has`](Self::has):
    ///
    /// - **Advertised, so ask — on either dialect.** rev2 makes those attributes base `LIST` data
    ///   (RFC 9051 §7.3.1) and defines no return option for them, which reads like a rev2 session
    ///   need never ask. A rev2 server that *also* advertises RFC 6154 may keep RFC 6154's rule
    ///   instead, and Dovecot's rev2 does: an extended `LIST` that does not ask comes back with
    ///   every role attribute stripped, so the sent copy has no folder to go to (`place.rs`).
    ///   Asking costs nothing where the attributes were coming anyway.
    /// - **Not advertised, so never ask.** On rev2 `has` is true for a server that never named RFC
    ///   6154, because rev2 folded the attributes in — but a client MUST NOT send a return option
    ///   the server has not advertised, and the server MUST answer `BAD` (RFC 9051 §6.3.9). Those
    ///   attributes arrive as base data or not at all.
    pub(crate) fn must_request_special_use(&self) -> bool {
        self.advertises(Extension::SpecialUse.atom())
    }

    /// Whether a `CREATE` may give the new folder a role (`USE`, RFC 6154 §3), the one answer
    /// the capability, a folder write and the sent copy's fallback folder all use.
    ///
    /// The server must advertise `CREATE-SPECIAL-USE`: never on a guess, since Dovecot takes an
    /// unadvertised `USE` and drops the role (DOVECOT-1). And the session must be able to read
    /// roles back ([`has`](Self::has) `SPECIAL-USE`: advertised, or base `LIST` data on rev2),
    /// or a create could not tell a landed retry from someone else's folder, nor confirm the role.
    pub(crate) fn may_create_with_role(&self) -> bool {
        self.has(Extension::CreateSpecialUse) && self.has(Extension::SpecialUse)
    }

    /// The dialect this session settled on, named as the protocol names it — for the
    /// connect trace a support session reads, never for a behavioural decision (those go
    /// through [`has`](Self::has), so a new dialect cannot silently change one).
    pub(crate) fn dialect(&self) -> &'static str {
        if self.rev2() {
            "IMAP4rev2"
        } else {
            "IMAP4rev1"
        }
    }

    /// Every extension this session may use, in declaration order so two logs compare.
    ///
    /// Reports what is **usable**, not what was advertised: on rev2 that includes the
    /// extensions folded into the base protocol, which is exactly the difference a
    /// support session is trying to see.
    pub(crate) fn available_extensions(&self) -> Vec<&'static str> {
        Extension::ALL
            .into_iter()
            .filter(|ext| self.has(*ext))
            .map(Extension::atom)
            .collect()
    }

    /// Whether mailbox names on this session's wire are modified UTF-7 (RFC 3501 §5.1.3)
    /// rather than UTF-8 (RFC 9051 §5.1) — the one place the dialect reaches the data.
    pub(crate) fn names_are_modified_utf7(&self) -> bool {
        !self.rev2()
    }
}

#[cfg(test)]
#[path = "capability_tests.rs"]
mod tests;
