//! What the Drafts folder holds after a draft is saved again on a server that names no stored copy
//! (no UIDPLUS), where the key of the copy to replace is its `Message-ID`.

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

use engine_core::{
    ids::{MessageIdHeader, ProviderKey},
    mail::{EmailAddress, MessageMetadata},
};
use engine_provider::Draft;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, DuplexStream, duplex};

use super::{delete_draft, put_draft};
use crate::{
    store::{MailStore, Namespaces},
    transport::Connection,
};

/// The folder: each message's text, and whether it is marked `\\Deleted`.
type Folder = Arc<Mutex<BTreeMap<u32, (String, bool)>>>;

/// A Drafts folder on a server with `capabilities`, which never says where an `APPEND` went.
async fn serve(stream: DuplexStream, folder: Folder, capabilities: &'static str) {
    let mut stream = BufReader::new(stream);
    stream.write_all(b"* OK ready\r\n").await.unwrap();
    loop {
        let mut line = String::new();
        if stream.read_line(&mut line).await.unwrap_or(0) == 0 {
            return;
        }
        let (tag, command) = line.trim_end().split_once(' ').unwrap();
        let mut stored = String::new();
        if command.starts_with("APPEND") {
            let size = command.rsplit_once('{').unwrap().1.trim_end_matches('}');
            stream.write_all(b"+ go on\r\n").await.unwrap();
            let mut message = vec![0; size.parse::<usize>().unwrap() + 2];
            stream.read_exact(&mut message).await.unwrap();
            stored = String::from_utf8(message).unwrap();
        }
        let said = {
            let mut held = folder.lock().unwrap();
            let words: Vec<&str> = command.split(' ').collect();
            match words[..] {
                ["CAPABILITY"] => format!("* CAPABILITY {capabilities}\r\n"),
                ["LIST", ..] => "* LIST (\\Drafts) \"/\" Drafts\r\n".to_owned(),
                ["SELECT", ..] => format!("* {} EXISTS\r\n* OK [UIDVALIDITY 7] v\r\n", held.len()),
                ["APPEND", ..] => {
                    let uid = held.keys().max().unwrap_or(&0) + 1;
                    held.insert(uid, (stored, false));
                    String::new()
                }
                ["UID", "SEARCH", .., id] => {
                    let id = id.trim_matches('"');
                    let found = held.iter().filter(|(_, (text, _))| text.contains(id));
                    let uids: Vec<String> = found.map(|(uid, _)| uid.to_string()).collect();
                    format!("* SEARCH {}\r\n", uids.join(" "))
                }
                ["UID", "STORE", uid, ..] => {
                    held.get_mut(&uid.parse().unwrap()).unwrap().1 = true;
                    String::new()
                }
                ["UID", "EXPUNGE", uid] => {
                    held.remove(&uid.parse().unwrap());
                    String::new()
                }
                _ => String::new(),
            }
        };
        let said = format!("{said}{tag} OK done\r\n");
        stream.write_all(said.as_bytes()).await.unwrap();
    }
}

async fn connected(folder: &Folder, capabilities: &'static str) -> Connection<DuplexStream> {
    let (client, server) = duplex(64 * 1024);
    tokio::spawn(serve(server, Arc::clone(folder), capabilities));
    let mut connection = Connection::open(client).await.unwrap();
    connection.negotiate().await.unwrap();
    connection
}

/// The draft saying `words`, under the one `Message-ID` a host keeps across its saves.
fn draft(words: &str) -> Draft {
    Draft::new(
        MessageIdHeader::new("kept-1@test.local").unwrap(),
        EmailAddress::new("alice@test.local"),
        vec![EmailAddress::new("bob@test.local")],
        "Hi",
        words,
    )
}

async fn save(
    connection: &mut Connection<DuplexStream>,
    words: &str,
    replacing: Option<&ProviderKey>,
) -> ProviderKey {
    let own = MailStore::own(&Namespaces::default());
    let draft = draft(words);
    put_draft(
        connection,
        &own,
        &draft,
        replacing,
        &MessageMetadata::default(),
    )
    .await
    .unwrap()
    .key
}

#[tokio::test]
async fn saving_again_under_the_same_message_id_keeps_the_new_copy() {
    let folder = Folder::default();
    let mut connection = connected(&folder, "IMAP4rev1 UIDPLUS").await;
    let key = save(&mut connection, "first words", None).await;
    assert_eq!(key.as_str(), "draft:kept-1@test.local");
    let key = save(&mut connection, "second words", Some(&key)).await;
    {
        let held = folder.lock().unwrap();
        assert_eq!(held.len(), 1, "{held:?}");
        assert!(held[&2].0.contains("second words"), "{held:?}");
    }
    let own = MailStore::own(&Namespaces::default());
    delete_draft(&mut connection, &own, &key).await.unwrap();
    assert!(folder.lock().unwrap().is_empty());
}

/// Without `UID EXPUNGE` the replaced copy is marked and stays, and the new one is left alone.
#[tokio::test]
async fn a_replaced_copy_the_server_cannot_remove_alone_is_marked() {
    let folder = Folder::default();
    let mut connection = connected(&folder, "IMAP4rev1").await;
    let key = save(&mut connection, "first words", None).await;
    save(&mut connection, "second words", Some(&key)).await;
    let held = folder.lock().unwrap();
    let marked: Vec<(u32, bool)> = held.iter().map(|(uid, (_, gone))| (*uid, *gone)).collect();
    assert_eq!(marked, [(1, true), (2, false)]);
}
