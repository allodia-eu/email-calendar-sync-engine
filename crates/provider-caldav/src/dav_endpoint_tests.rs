//! One endpoint, several subjects: each has a discovery, a credential scope and a gate of its
//! own, and a kept discovery costs no request. The fake challenges every anonymous request,
//! answers by the `Authorization` it is sent, and records what it saw.

use std::{
    io::Write,
    net::TcpListener,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

use engine_http::test_server::{authorization, read_request_blocking};
use engine_provider::{
    Credential, CredentialSource, CredentialSubject, EndpointLimits, FixedCredential,
};

use crate::{CalDavError, DavEndpoint, DavEndpointConfig, test_support::multistatus};

/// `(method, path, authorization)` of a request.
type Seen = (String, String, Option<String>);

struct Fake {
    base: String,
    seen: Arc<Mutex<Vec<Seen>>>,
    refuse: Arc<Mutex<bool>>,
    discoveries: Arc<AtomicUsize>,
}

fn response(status: &str, headers: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

impl Fake {
    fn serve() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let refuse = Arc::new(Mutex::new(false));
        let discoveries = Arc::new(AtomicUsize::new(0));
        let (record, refusing, count) = (
            Arc::clone(&seen),
            Arc::clone(&refuse),
            Arc::clone(&discoveries),
        );
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let text = String::from_utf8_lossy_owned(read_request_blocking(&mut stream));
                let mut words = text.split_whitespace();
                let method = words.next().unwrap_or_default().to_owned();
                let path = words.next().unwrap_or_default().to_owned();
                let token = authorization(&text);
                record
                    .lock()
                    .unwrap()
                    .push((method.clone(), path.clone(), token.clone()));
                let user = token
                    .as_deref()
                    .and_then(|t| t.strip_prefix("Bearer token-"))
                    .map(str::to_owned);
                let reply = match user {
                    None => response(
                        "401 Unauthorized",
                        "WWW-Authenticate: Bearer realm=\"fake\"\r\n",
                        "",
                    ),
                    Some(_) if *refusing.lock().unwrap() => response(
                        "401 Unauthorized",
                        "WWW-Authenticate: Bearer realm=\"fake\"\r\n",
                        "",
                    ),
                    Some(user) if method == "OPTIONS" => {
                        response("200 OK", "DAV: 1, calendar-access\r\n", "")
                            .replace("{user}", &user)
                    }
                    Some(user) => {
                        count.fetch_add(1, Ordering::SeqCst);
                        multistatus(&format!(
                            "<?xml version=\"1.0\"?><d:multistatus xmlns:d=\"DAV:\" \
                             xmlns:c=\"urn:ietf:params:xml:ns:caldav\"><d:response>\
                             <d:href>{path}</d:href><d:propstat><d:prop>\
                             <d:current-user-principal><d:href>/principals/{user}/</d:href>\
                             </d:current-user-principal>\
                             <c:calendar-home-set><d:href>/cal/{user}/</d:href>\
                             </c:calendar-home-set></d:prop>\
                             <d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>\
                             </d:multistatus>"
                        ))
                    }
                };
                let _ = stream.write_all(reply.as_bytes());
            }
        });
        Self {
            base,
            seen,
            refuse,
            discoveries,
        }
    }

    fn endpoint(&self, limits: EndpointLimits) -> DavEndpoint {
        DavEndpoint::new(
            DavEndpointConfig::new(&self.base, engine_http::test_server::user_agent())
                .with_limits(limits),
        )
        .expect("an endpoint")
    }

    fn requests(&self) -> usize {
        self.seen.lock().unwrap().len()
    }

    fn discoveries(&self) -> usize {
        self.discoveries.load(Ordering::SeqCst)
    }
}

fn source(user: &str) -> Arc<dyn CredentialSource> {
    Arc::new(FixedCredential::new(
        CredentialSubject::new(user),
        Credential::bearer(format!("token-{user}")),
    ))
}

async fn connect(endpoint: &DavEndpoint, user: &str) -> Result<crate::CalDavProvider, CalDavError> {
    endpoint
        .bind(source(user))
        .connect_calendars("/.well-known/caldav", None)
        .await
}

#[tokio::test]
async fn two_subjects_on_one_endpoint_each_discover_their_own_home_with_their_own_credential() {
    let fake = Fake::serve();
    let endpoint = fake.endpoint(EndpointLimits::new());
    let a = connect(&endpoint, "a").await.expect("a connects");
    let b = connect(&endpoint, "b").await.expect("b connects");
    assert!(a.home().ends_with("/cal/a/"), "{}", a.home());
    assert!(b.home().ends_with("/cal/b/"), "{}", b.home());
    for (_, path, token) in fake.seen.lock().unwrap().iter() {
        match token.as_deref() {
            Some("Bearer token-a") => assert!(!path.contains("/b/"), "{path}"),
            Some("Bearer token-b") => assert!(!path.contains("/a/"), "{path}"),
            Some(other) => panic!("{other}"),
            None => {}
        }
    }
}

#[tokio::test]
async fn a_kept_discovery_makes_no_request() {
    let fake = Fake::serve();
    let endpoint = fake.endpoint(EndpointLimits::new());
    connect(&endpoint, "a").await.expect("connects");
    let before = fake.requests();
    let again = connect(&endpoint, "a").await.expect("connects again");
    assert_eq!(fake.requests(), before, "nothing was sent");
    assert!(again.home().ends_with("/cal/a/"));
}

#[tokio::test]
async fn what_one_subject_answered_is_not_answered_for_another() {
    let fake = Fake::serve();
    let endpoint = fake.endpoint(EndpointLimits::new());
    connect(&endpoint, "a").await.expect("a connects");
    let from = fake.requests();
    connect(&endpoint, "b").await.expect("b connects");
    let seen = fake.seen.lock().unwrap();
    assert_eq!(
        seen[from].2, None,
        "B's first request waits for the server's challenge, as A's did"
    );
}

#[tokio::test]
async fn a_refused_credential_drops_that_subjects_discovery_only() {
    let fake = Fake::serve();
    let endpoint = fake.endpoint(EndpointLimits::new());
    let a = connect(&endpoint, "a").await.expect("a connects");
    connect(&endpoint, "b").await.expect("b connects");
    assert_eq!(fake.discoveries(), 2);
    *fake.refuse.lock().unwrap() = true;
    let listed = engine_provider::CalendarSync::sync_calendars(
        &a,
        &engine_core::ids::AccountId::try_from("a").unwrap(),
        None,
    )
    .await;
    assert!(listed.is_err(), "the server refuses A's credential");
    *fake.refuse.lock().unwrap() = false;
    connect(&endpoint, "b").await.expect("b again");
    assert_eq!(fake.discoveries(), 2, "B's discovery was kept");
    connect(&endpoint, "a").await.expect("a again");
    assert_eq!(fake.discoveries(), 3, "A's was made again");
}

#[tokio::test]
async fn a_forgotten_or_evicted_subject_discovers_again() {
    let fake = Fake::serve();
    let endpoint = fake.endpoint(EndpointLimits::new().with_max_subjects(1));
    connect(&endpoint, "a").await.expect("a");
    connect(&endpoint, "b").await.expect("b");
    connect(&endpoint, "a").await.expect("a again");
    assert_eq!(fake.discoveries(), 3, "A was evicted by B");
    endpoint.forget(&CredentialSubject::new("a"));
    connect(&endpoint, "a").await.expect("a once more");
    assert_eq!(fake.discoveries(), 4);
}

#[tokio::test]
async fn talk_is_served_on_the_endpoints_own_origin_only() {
    let fake = Fake::serve();
    let endpoint = fake.endpoint(EndpointLimits::new());
    assert!(endpoint.bind(source("a")).talk(&fake.base).is_ok());
    assert!(
        endpoint
            .bind(source("a"))
            .talk("https://elsewhere.example.com")
            .is_err()
    );
}

#[tokio::test]
async fn a_refusal_from_an_origin_remote_content_named_does_not_drop_the_discovery() {
    use crate::{target::Target, transport::DavExecutor};

    let fake = Fake::serve();
    let endpoint = fake.endpoint(EndpointLimits::new());
    let foreign = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/photo.jpg", foreign.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in foreign.incoming() {
            let Ok(mut stream) = stream else { break };
            let _ = read_request_blocking(&mut stream);
            let _ = stream.write_all(
                response(
                    "401 Unauthorized",
                    "WWW-Authenticate: Bearer realm=\"x\"\r\n",
                    "",
                )
                .as_bytes(),
            );
        }
    });
    connect(&endpoint, "a").await.expect("a connects");
    let client = endpoint.bind(source("a")).client();
    assert!(client.get_bytes(Target::Issued(&url)).await.is_err());
    connect(&endpoint, "a").await.expect("a again");
    assert_eq!(
        fake.discoveries(),
        1,
        "the foreign 401 judged nothing the account kept"
    );
}
