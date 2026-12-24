//! How a stored sign-in stands, and why it has no access token to give.

use engine_provider::Secret;

use crate::{
    GrantRecord, IssuerError, Timestamp, ports::PortError, record::RecordError, schedule::State,
};

/// An access token that worked when it was handed out.
#[derive(Debug, Clone)]
pub struct AccessToken {
    secret: Secret,
    expires_at: Timestamp,
}

impl AccessToken {
    pub(crate) fn new(secret: Secret, expires_at: Timestamp) -> Self {
        Self { secret, expires_at }
    }

    /// The token to present.
    pub fn secret(&self) -> &Secret {
        &self.secret
    }

    /// When it expires.
    pub fn expires_at(&self) -> Timestamp {
        self.expires_at
    }

    pub(crate) fn is(&self, other: &Secret) -> bool {
        self.secret.expose() == other.expose()
    }
}

/// How a sign-in stands, for a host to show. Nothing but [`SignInAgain`](Self::SignInAgain) asks a
/// person for anything.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Standing {
    /// There is an access token that works.
    Working,
    /// There is none now, and the next attempt to get one may be made at `next_try`: "waiting to
    /// connect". What is cached stays readable and queued work stays queued.
    Waiting {
        /// When.
        next_try: Timestamp,
    },
    /// The person is to be asked to sign in again. The grant is still tried, and a success
    /// withdraws this.
    SignInAgain(SignInReason),
    /// Nothing is stored.
    SignedOut,
    /// A credential is stored that is no grant, or a grant without a refresh token whose access
    /// token no longer works.
    NotRenewable,
    /// A newer release stored this sign-in: this one leaves it alone.
    StoredByNewer,
    /// What is stored cannot be read. A new sign-in replaces it.
    Unreadable,
}

/// Why a person is asked to sign in again.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum SignInReason {
    /// The issuer has refused the grant for an hour or more, three times at least.
    Refused,
    /// The issuer has answered with other errors for a day. Its own words say more than the
    /// library can, where the last answer had any and came in this process.
    Failing(Option<IssuerError>),
}

/// Why there is no access token to give.
#[derive(Debug, Clone, thiserror::Error)]
#[non_exhaustive]
pub enum GrantError {
    /// The next attempt may be made at `until`; asking earlier makes no request.
    #[error("waiting to refresh until {}", until.as_unix())]
    Waiting {
        /// When.
        until: Timestamp,
    },
    /// The issuer could not be reached. Nothing was presented, and nothing about the grant
    /// changed.
    #[error("the issuer cannot be reached: {0}")]
    Unreachable(String),
    /// The person has to sign in again.
    #[error("a new sign-in is needed")]
    SignInAgain(SignInReason),
    /// Nothing is stored: the person signed out.
    #[error("signed out")]
    SignedOut,
    /// There is no refresh token to refresh with.
    #[error("the stored credential cannot be refreshed")]
    NotRenewable,
    /// What is stored is not this release's to use.
    #[error(transparent)]
    Record(#[from] RecordError),
    /// The store failed. What the issuer answered, if it did, is kept and stored as soon as the
    /// store takes it ([`Grant::finish`](crate::Grant::finish)).
    #[error("credential store: {0}")]
    Store(PortError),
    /// The refresh guard could not be had, so nothing was presented.
    #[error("refresh guard: {0}")]
    Guard(PortError),
    /// The stored sign-in changed while it was being refreshed: a new sign-in, or another process.
    /// Ask again.
    #[error("the sign-in was replaced")]
    Replaced,
    /// The operating system gives no time to refresh in, or took it back. The next attempt is for
    /// when the process runs again.
    #[error("the process is about to be suspended")]
    Suspending,
    /// A new sign-in brought no refresh token, and one is stored that may be this person's or
    /// another's. Nothing was changed. The person signs in again with a request that makes the
    /// issuer give one (`prompt=consent` at many). At an issuer that never gives one again, the
    /// host calls [`sign_out`](crate::Grant::sign_out) and then `sign_in` with the same tokens, and
    /// its own document, which signing out erases.
    #[error("the issuer gave no refresh token, and one is stored")]
    NoRefreshToken,
    /// The runtime ended the attempt. The record says how far it got.
    #[error("the attempt was interrupted")]
    Interrupted,
}

/// What a record allows at one moment.
#[derive(Debug)]
pub(crate) enum Verdict {
    /// Present this token; `refresh` when it is time for the next one.
    Present { token: AccessToken, refresh: bool },
    /// Nothing to present, and a refresh may start.
    Refresh,
    /// Nothing to present, for this reason.
    Nothing(GrantError),
}

impl Verdict {
    /// Judges `record` at `now`. `said` is the issuer's last error, for the reason.
    pub(crate) fn of(record: &GrantRecord, now: Timestamp, said: Option<&IssuerError>) -> Self {
        let state = record.state();
        let renewable = record.expected().is_some();
        let due = state.due(now);
        if let Some(token) = record.access_token().filter(|_| state.access_works(now)) {
            let refresh = renewable && due <= now;
            return Self::Present { token, refresh };
        }
        if !renewable {
            return Self::Nothing(GrantError::NotRenewable);
        }
        if due <= now {
            return Self::Refresh;
        }
        Self::Nothing(match reason(&state, said) {
            Some(reason) => GrantError::SignInAgain(reason),
            None => GrantError::Waiting { until: due },
        })
    }
}

/// How `record` stands at `now`.
pub(crate) fn standing(
    record: &GrantRecord,
    now: Timestamp,
    said: Option<&IssuerError>,
) -> Standing {
    let state = record.state();
    if state.access_works(now) && record.access_token().is_some() {
        return Standing::Working;
    }
    if record.expected().is_none() {
        return Standing::NotRenewable;
    }
    reason(&state, said).map_or(
        Standing::Waiting {
            next_try: state.due(now),
        },
        Standing::SignInAgain,
    )
}

fn reason(state: &State, said: Option<&IssuerError>) -> Option<SignInReason> {
    state.notice.then(|| {
        if state.failing_since.is_some() && !state.refused_for_good() {
            SignInReason::Failing(said.cloned())
        } else {
            SignInReason::Refused
        }
    })
}
