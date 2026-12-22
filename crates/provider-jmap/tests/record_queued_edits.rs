//! Records a store file whose outbox holds edits that have not gone, from a sync against the
//! seeded Stalwart harness: `store-sqlite/tests/fixtures/queued_edits.db`, with the manifest
//! `queued_edits.json` beside it. `store-sqlite/tests/queued_edits.rs` opens it, and the README
//! there says what it holds.
//!
//! Everything goes through the host facade ([`Engine`]) and the real adapter: an edit that could
//! not go out was sent over a connection that had been cut, and one that succeeded reached the
//! server. No row is written by hand.
//!
//! Ignored, because it overwrites the files. The messages it edits are its own, planted in the
//! seeded account and destroyed at the end:
//!
//! ```sh
//! STALWART_HTTP_ADDR=127.0.0.1:18080 \
//!   cargo test -p provider-jmap --test record_queued_edits -- --ignored
//! ```

use core::time::Duration;
use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
    process::Command,
};

use engine_api::{
    AccountId, Engine, FailureClass, IgnoreCommits, MailEdit, MailEditSent, MailboxId, PendingOpId,
    PendingOpState, ProviderKey, StreamTuning,
};
use provider_jmap::{Credentials, JmapConfig, JmapProvider};
use serde_json::{Map, Value, json};
use stalwart_harness::Harness;
use tokio::{
    net::{TcpListener, TcpStream},
    task::{JoinHandle, JoinSet},
};

/// The schema the committed file has. A later engine writes another file, and the point of this
/// one is that an earlier engine wrote it.
const SCHEMA_VERSION: u32 = 28;

/// The account the harness seeds, the only one that may be recorded.
const SEEDED: &str = "alice@test.local";

/// Starts every planted subject. No other suite's marker contains it.
const MARKER: &str = "queuededits";

/// A TCP forwarder in front of the server, so the connection of a working provider can be cut.
struct Link {
    addr: SocketAddr,
    forwarding: JoinHandle<()>,
}

impl Link {
    async fn to(target: String) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("address");
        let forwarding = tokio::spawn(async move {
            // Owned by this task, so aborting it closes every connection with the listener.
            let mut open = JoinSet::new();
            while let Ok((mut client, _)) = listener.accept().await {
                let target = target.clone();
                open.spawn(async move {
                    if let Ok(mut server) = TcpStream::connect(target).await {
                        let _ = tokio::io::copy_bidirectional(&mut client, &mut server).await;
                    }
                });
            }
        });
        Self { addr, forwarding }
    }

    /// Cuts the connection: what is open closes, and a new one is refused.
    async fn cut(self) {
        self.forwarding.abort();
        let _ = self.forwarding.await;
        assert!(
            TcpStream::connect(self.addr).await.is_err(),
            "the link still accepts connections"
        );
    }
}

/// The recording: the store being written, the server beside it, and what the manifest will say.
struct Recording<'a> {
    harness: &'a Harness,
    engine: Engine,
    account: AccountId,
    operations: Vec<Value>,
}

impl Recording<'_> {
    fn auth(&self) -> (&str, &str) {
        (&self.harness.account, &self.harness.password)
    }

    /// One JMAP call as the seeded account, beside the engine.
    fn call(&self, method: &str, mut arguments: Value) -> Value {
        let session = self.harness.jmap_session_as(self.auth()).expect("session");
        arguments["accountId"] = session["primaryAccounts"]["urn:ietf:params:jmap:mail"].clone();
        let body = json!({
            "using": ["urn:ietf:params:jmap:core", "urn:ietf:params:jmap:mail"],
            "methodCalls": [[method, arguments, "c"]],
        });
        let answer = self
            .harness
            .jmap_post_as(self.auth(), body.to_string().as_bytes())
            .expect("answer");
        let answer: Value = serde_json::from_slice(&answer.body).expect("JSON");
        assert_eq!(answer["methodResponses"][0][0], method, "{answer}");
        answer["methodResponses"][0][1].clone()
    }

    /// Plants a read message in the mailbox with `role` and changes it as `patch` says.
    fn plant(&self, role: &str, subject: &str, patch: &Value) -> ProviderKey {
        let id = self
            .harness
            .plant_dated_email_as(
                self.auth(),
                role,
                &format!("{MARKER} {subject}"),
                "2026-12-01T09:00:00Z",
            )
            .expect("planted");
        if patch.as_object().is_some_and(|patch| !patch.is_empty()) {
            let set = self.call("Email/set", json!({"update": {id.as_str(): patch}}));
            assert!(set["updated"].get(&id).is_some(), "not changed: {set}");
        }
        ProviderKey::new(id).expect("key")
    }

    async fn sync(&self, provider: &JmapProvider) {
        let report = self
            .engine
            .sync_mail(
                core::slice::from_ref(provider),
                &self.account,
                StreamTuning::responsive(),
                &IgnoreCommits,
            )
            .await;
        assert!(
            report.account_steps.is_ok()
                && matches!(report.mailboxes, Some(Ok(_)))
                && report.folders.iter().all(|folder| folder.result.is_ok()),
            "{report:?}"
        );
    }

    /// Queues `edit`, sends it over `provider` if there is one, and notes it for the manifest.
    async fn edit(
        &mut self,
        case: &str,
        how: &str,
        edit: MailEdit,
        provider: Option<&JmapProvider>,
    ) -> (PendingOpId, Option<MailEditSent>) {
        let idempotency = format!("queued-edit-{}", self.operations.len() + 1);
        let op = self
            .engine
            .queue_mail_edit(&self.account, &idempotency, &edit)
            .await
            .expect("queued");
        let sent = match provider {
            Some(provider) => Some(
                self.engine
                    .send_mail_edit(provider, &self.account, op, &edit)
                    .await
                    .expect("sent or parked"),
            ),
            None => None,
        };
        self.operations.push(json!({
            "op": op,
            "case": case,
            "how": how,
            "idempotency_key": idempotency,
            "edit": edit,
        }));
        (op, sent)
    }

    /// An edit made over the cut connection: attempted once, failed for now, waiting.
    async fn offline(&mut self, case: &str, edit: MailEdit, cut: &JmapProvider) {
        let how = "Sent over a cut connection: one attempt, a retryable failure, waiting.";
        let (op, sent) = self.edit(case, how, edit, Some(cut)).await;
        assert!(
            matches!(sent, Some(MailEditSent::Queued { .. })),
            "op {op:?} did not park: {sent:?}"
        );
    }

    /// An edit the server applied.
    async fn online(&mut self, case: &str, edit: MailEdit, provider: &JmapProvider) {
        let how = "Sent to the server, which applied it.";
        let (op, sent) = self.edit(case, how, edit, Some(provider)).await;
        assert!(
            matches!(sent, Some(MailEditSent::Applied(_))),
            "op {op:?} was not applied: {sent:?}"
        );
    }

    /// An edit queued and never attempted, as when the account has no connection at all.
    async fn unattempted(&mut self, case: &str, edit: MailEdit) {
        let how = "Queued and never sent: no attempt, due at once.";
        self.edit(case, how, edit, None).await;
    }

    /// Where the outbox stands, added to each operation.
    async fn note_outbox(&mut self) {
        let outbox = self.engine.outbox(&self.account).await.expect("outbox");
        for noted in &mut self.operations {
            let op: PendingOpId = serde_json::from_value(noted["op"].clone()).expect("op");
            let state = self.engine.pending_op_state(op).await.expect("state");
            noted["state"] = json!(format!("{:?}", state.expect("known op")));
            if let Some(row) = outbox.iter().find(|row| row.id == op) {
                assert_eq!(row.state, PendingOpState::Pending, "{row:?}");
                assert!(
                    matches!(
                        (row.attempts, row.failure_class),
                        (0, None) | (1, Some(FailureClass::Retryable))
                    ),
                    "{row:?}"
                );
                noted["attempts"] = json!(row.attempts);
                noted["next_attempt_at"] = json!(row.next_attempt_at);
            }
        }
    }

    /// What the server holds, asked beside the engine.
    fn server_state(&self, messages: &[(&str, &ProviderKey)]) -> Value {
        let mailboxes = self.call(
            "Mailbox/get",
            json!({"ids": null, "properties": ["name", "role", "parentId"]}),
        );
        let ids: Vec<&str> = messages.iter().map(|(_, key)| key.as_str()).collect();
        let emails = self.call(
            "Email/get",
            json!({"ids": ids, "properties": ["subject", "mailboxIds", "keywords"]}),
        );
        let by_name: Map<String, Value> = messages
            .iter()
            .map(|(name, key)| {
                let email = emails["list"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|email| email["id"] == key.as_str())
                    .expect("the message is on the server");
                ((*name).to_owned(), email.clone())
            })
            .collect();
        json!({
            "mailboxes": mailboxes["list"],
            "email_state": emails["state"],
            "messages": by_name,
        })
    }

    /// The mailbox with this role, or of this name.
    fn mailbox(&self, name_or_role: &str) -> MailboxId {
        let listed = self.call(
            "Mailbox/get",
            json!({"ids": null, "properties": ["name", "role", "parentId"]}),
        );
        let found = listed["list"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|m| {
                (m["role"] == name_or_role || m["name"] == name_or_role) && m["parentId"].is_null()
            })
            .and_then(|m| m["id"].as_str())
            .unwrap_or_else(|| panic!("no mailbox {name_or_role}: {listed}"));
        MailboxId::try_from(found).expect("mailbox id")
    }
}

/// Runs git in this checkout and returns what it printed.
fn git(arguments: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(root())
        .args(arguments)
        .output()
        .expect("git runs");
    assert!(out.status.success(), "git {arguments:?}: {out:?}");
    String::from_utf8(out.stdout)
        .expect("UTF-8")
        .trim()
        .to_owned()
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// The commit of `main` whose engine is running: this checkout may add tests to it, and no more.
/// What decides the engine is its sources, its manifests, the lock file and the toolchain, whether
/// a difference is committed, only in the working tree, or in a file git does not track.
fn engine_revision() -> String {
    const ENGINE: [&str; 5] = [
        "crates/*/src/**",
        "Cargo.toml",
        "Cargo.lock",
        "crates/*/Cargo.toml",
        "rust-toolchain.toml",
    ];
    let base = git(&["merge-base", "HEAD", "origin/main"]);
    let changed = [&["diff", "--name-only", base.as_str(), "--"], &ENGINE[..]].concat();
    assert_eq!(git(&changed), "", "the engine is not the one at {base}");
    let untracked = [&["ls-files", "--others", "--"], &ENGINE[..]].concat();
    assert_eq!(git(&untracked), "", "untracked files in the engine");
    base
}

/// Refuses any server but one on this machine and any account but the seeded one: what the
/// recorder syncs is committed to a public repository.
fn refuse_a_real_mailbox(harness: &Harness) {
    let addr: SocketAddr = harness
        .http_addr
        .parse()
        .expect("STALWART_HTTP_ADDR is an IP address and a port");
    assert!(addr.ip().is_loopback(), "{addr} is not this machine");
    assert_eq!(harness.account, SEEDED, "not the seeded account");
}

/// The pinned image the harness runs.
fn server_image() -> String {
    std::fs::read_to_string(root().join("docker/stalwart/docker-compose.yml"))
        .expect("compose file")
        .lines()
        .find_map(|line| line.trim().strip_prefix("image: ").map(str::to_owned))
        .expect("an image")
}

async fn connect(harness: &Harness, addr: &str) -> JmapProvider {
    JmapProvider::connect(JmapConfig::new(
        format!("http://{addr}"),
        Credentials::basic(&harness.account, &harness.password),
        engine_http::test_server::user_agent(),
    ))
    .await
    .expect("connect")
}

fn sweep(harness: &Harness) {
    let auth = (harness.account.as_str(), harness.password.as_str());
    let planted = harness.emails_with_subject_as(auth, MARKER).expect("query");
    harness.destroy_emails_as(auth, &planted).expect("destroy");
}

#[allow(
    clippy::too_many_lines,
    reason = "one recording, whose order is what it records"
)]
#[tokio::test]
#[ignore = "writes store-sqlite/tests/fixtures/queued_edits.db"]
async fn record_a_store_with_queued_edits() {
    let harness = Harness::from_env().expect("STALWART_HTTP_ADDR names the seeded harness");
    refuse_a_real_mailbox(&harness);
    harness
        .wait_until_ready(Duration::from_secs(30))
        .expect("harness ready");
    let revision = engine_revision();
    sweep(&harness);

    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("queued_edits.db");
    let mut recording = Recording {
        harness: &harness,
        engine: Engine::open(&path).expect("open"),
        account: AccountId::try_from("jmap").expect("account id"),
        operations: Vec::new(),
    };
    let schema = recording.engine.schema_status().await.expect("schema");
    assert_eq!(
        schema.version, SCHEMA_VERSION,
        "record this on an engine that writes the schema it is kept for"
    );

    let (inbox, trash) = (recording.mailbox("inbox"), recording.mailbox("trash"));
    let (archive, projects) = (recording.mailbox("Archive"), recording.mailbox("Projects"));
    let also_in_projects = json!({ format!("mailboxIds/{}", projects.as_str()): true });
    let unread = json!({"keywords/$seen": null});
    let as_planted = json!({});
    let filed_twice = recording.plant("trash", "in Trash and in Projects", &also_in_projects);
    let trash_only = recording.plant("trash", "in Trash only", &as_planted);
    let flagged = recording.plant("inbox", "flagged, then unflagged", &as_planted);
    let moved_twice = recording.plant("inbox", "archived, then filed in Projects", &as_planted);
    let moved_then_read = recording.plant("inbox", "archived, then read", &unread);
    let opposite = recording.plant("inbox", "marked unread, then read", &as_planted);

    let provider = connect(&harness, &harness.http_addr).await;
    let link = Link::to(harness.http_addr.clone()).await;
    let cut = connect(&harness, &link.addr.to_string()).await;
    recording.sync(&provider).await;
    link.cut().await;

    // Everything that waits, made while the connection is down.
    let case = "delete, filed elsewhere too";
    let edit = MailEdit::delete(filed_twice.clone());
    recording.offline(case, edit, &cut).await;
    let case = "delete, in Trash only";
    let edit = MailEdit::delete(trash_only.clone());
    recording.offline(case, edit, &cut).await;
    let keyword_replaced = "keyword change replaced by a newer one";
    let edit = MailEdit::set_flagged(flagged.clone(), true);
    recording.offline(keyword_replaced, edit, &cut).await;
    let move_replaced = "move replaced by a newer one";
    let edit = MailEdit::move_from(moved_twice.clone(), inbox.clone(), archive.clone());
    recording.offline(move_replaced, edit, &cut).await;
    let read_after_move = "move, then a mark as read";
    let edit = MailEdit::move_from(moved_then_read.clone(), inbox.clone(), archive.clone());
    recording.offline(read_after_move, edit, &cut).await;
    let both_wait = "edit and its opposite, both waiting";
    let edit = MailEdit::mark_seen(opposite.clone(), false);
    recording.offline(both_wait, edit, &cut).await;

    // The newer edits: three that reached the server past the waiting one, and one that waits
    // behind it.
    let edit = MailEdit::set_flagged(flagged.clone(), false);
    recording.online(keyword_replaced, edit, &provider).await;
    let edit = MailEdit::move_from(moved_twice.clone(), inbox, projects);
    recording.online(move_replaced, edit, &provider).await;
    let edit = MailEdit::mark_seen(moved_then_read.clone(), true);
    recording.online(read_after_move, edit, &provider).await;
    let edit = MailEdit::mark_seen(opposite.clone(), true);
    recording.unattempted(both_wait, edit).await;

    recording.sync(&provider).await;
    recording.note_outbox().await;
    let server_state = recording.server_state(&[
        ("filed_twice", &filed_twice),
        ("trash_only", &trash_only),
        ("flagged_then_unflagged", &flagged),
        ("moved_twice", &moved_twice),
        ("moved_then_read", &moved_then_read),
        ("unread_then_read", &opposite),
    ]);
    let in_trash = &server_state["messages"]["trash_only"]["mailboxIds"];
    assert_eq!(in_trash, &json!({ trash.as_str(): true }));
    let manifest = json!({
        "engine_revision": revision,
        "schema_version": schema.version,
        "server": server_image(),
        "login": harness.account,
        "account": recording.account,
        "operations": recording.operations,
        "server_state": server_state,
    });

    recording.engine.vacuum().await.expect("vacuum");
    drop(recording);
    // A copy of the one file is the whole store only once its log is written back and gone.
    assert!(!path.with_extension("db-wal").exists(), "the log is open");
    let fixtures = root().join("crates/store-sqlite/tests/fixtures");
    std::fs::copy(&path, fixtures.join("queued_edits.db")).expect("copy");
    let mut text = serde_json::to_string_pretty(&manifest).expect("encode");
    text.push('\n');
    std::fs::write(fixtures.join("queued_edits.json"), text).expect("write");
    sweep(&harness);
}
