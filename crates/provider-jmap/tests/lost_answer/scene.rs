//! The scratch folders and the message one case works on, and what each verb does to them.

use engine_core::{
    ids::{MailboxId, MessageIdHeader, ProviderKey},
    mail::{EmailAddress, Keyword, LabelId, MailboxRole, Message, MessageMetadata, SystemKeyword},
    sync::SyncUpdate,
    write::PendingOpKind,
};
use engine_provider::{
    Draft, LabelChange, MailEdit, MailboxEdit, MailboxWrites, MessageReport, Provider,
    ReportVerdict,
};
use engine_sync::{DraftPut, MailboxChange, MailboxPlace};
use serde_json::Value;

use super::{Site, Verb, account};

pub(super) fn flagged() -> Keyword {
    Keyword::system(SystemKeyword::Flagged)
}

fn label() -> Keyword {
    Keyword::new("zz-engine-test-lost-answer").unwrap()
}

/// A payload as the outbox stores it.
fn stored(value: &impl serde::Serialize) -> Value {
    serde_json::to_value(value).unwrap()
}

/// The scratch folders and the message one case works on.
pub(super) struct Scene<'a, S: Site> {
    pub(super) site: &'a S,
    pub(super) folder: MailboxId,
    pub(super) other: MailboxId,
    pub(super) message_id: String,
}

impl<S: Site> Scene<'_, S> {
    async fn folders(&self) -> Vec<engine_core::mail::Mailbox> {
        let direct = self.site.direct(&self.folder).await;
        let SyncUpdate::Snapshot { objects, .. } = direct
            .sync_mailboxes(&account(), None)
            .await
            .unwrap()
            .update
        else {
            panic!("a cursorless folder sync is a snapshot");
        };
        objects
    }

    async fn role(&self, role: &MailboxRole) -> MailboxId {
        let folders = self.folders().await;
        let found = folders.iter().find(|m| m.role.as_ref() == Some(role));
        found
            .unwrap_or_else(|| panic!("a {role:?} folder"))
            .id
            .clone()
    }

    async fn named(&self, name: &str) -> Option<MailboxId> {
        let folders = self.folders().await;
        folders
            .into_iter()
            .find(|folder| folder.name == name)
            .map(|folder| folder.id)
    }

    /// The copies of the case's message in `mailbox`.
    pub(super) async fn copies(&self, mailbox: &MailboxId) -> Vec<Message> {
        let direct = self.site.direct(mailbox).await;
        let SyncUpdate::Snapshot { objects, .. } =
            direct.sync_email(&account(), None).await.unwrap().update
        else {
            panic!("a cursorless sync is a snapshot");
        };
        objects
            .into_iter()
            .filter(|m| m.mailboxes.contains(mailbox))
            .filter(|m| {
                let mut ids = m.envelope.message_id.iter();
                ids.any(|id| id.as_str() == self.message_id)
            })
            .collect()
    }

    pub(super) async fn only(&self, mailbox: &MailboxId) -> Message {
        let mut copies = self.copies(mailbox).await;
        assert_eq!(copies.len(), 1, "one copy in {mailbox:?}");
        copies.remove(0)
    }

    /// The copies of the case's message where a delete took it from.
    pub(super) async fn left_by_a_delete(&self) -> Vec<Message> {
        let from = self.site.deletes_from(&self.folder).await;
        self.copies(&from).await
    }

    async fn edit(&self, edit: MailEdit) {
        let direct = self.site.direct(&self.folder).await;
        direct.edit_mail(&account(), &edit).await.unwrap();
    }

    async fn edit_folder(&self, edit: MailboxEdit) -> Option<MailboxId> {
        let direct = self.site.direct(&self.folder).await;
        let made = direct.edit_mailbox(&account(), &edit).await.unwrap();
        made.mailbox
    }

    /// Makes what `verb` needs beside the message.
    pub(super) async fn prepare(&self, verb: Verb, key: &ProviderKey) {
        match verb {
            Verb::LabelDelete => self.set_label(key.clone()).await,
            Verb::LabelDeleteSecond => {
                self.set_label(key.clone()).await;
                let other = self.only(&self.other).await;
                self.set_label(other.id.key().clone()).await;
            }
            Verb::Delete | Verb::DeleteRemoval => {
                let from = self.site.deletes_from(&self.folder).await;
                if from != self.folder {
                    self.edit(MailEdit::move_to(key.clone(), from)).await;
                }
            }
            Verb::FolderTreeDelete => {
                let beneath = MailboxEdit::create("Beneath".to_owned(), Some(self.other.clone()));
                self.edit_folder(beneath).await;
            }
            _ => {}
        }
    }

    /// What the case's draft is.
    fn draft(&self) -> Draft {
        Draft::new(
            MessageIdHeader::new(&self.message_id).unwrap(),
            EmailAddress::new("alice@test.local"),
            vec![EmailAddress::new("bob@test.local")],
            "Lost answer",
            "Saved as a draft by the live test (never sent).",
        )
    }

    /// What a host queues for `verb`.
    pub(super) async fn op(&self, verb: Verb, key: &ProviderKey) -> (PendingOpKind, Value) {
        let place = MailboxPlace {
            name: self.name_of(&self.other).await,
            parent: None,
        };
        match verb {
            Verb::Flag => (
                PendingOpKind::MailEdit,
                stored(&MailEdit::set_flagged(key.clone(), true)),
            ),
            Verb::Move => (
                PendingOpKind::MailEdit,
                stored(&MailEdit::move_to(key.clone(), self.other.clone())),
            ),
            Verb::FlagAndUnflag => {
                let edit = MailEdit::SetKeywords {
                    target: key.clone(),
                    add: std::iter::once(flagged()).collect(),
                    remove: std::iter::once(Keyword::system(SystemKeyword::Seen)).collect(),
                };
                (PendingOpKind::MailEdit, stored(&edit))
            }
            Verb::Delete | Verb::DeleteRemoval => (
                PendingOpKind::MailEdit,
                stored(&MailEdit::delete(key.clone())),
            ),
            Verb::Report | Verb::ReportMove => {
                let place = if verb == Verb::Report {
                    &self.folder
                } else {
                    &self.other
                };
                let report = MessageReport::new(key.clone(), ReportVerdict::Junk, place.clone());
                (PendingOpKind::MailReport, stored(&report))
            }
            Verb::DraftSave | Verb::DraftSaveAgain => {
                let metadata = MessageMetadata::default();
                let mut replacing = None;
                if verb == Verb::DraftSaveAgain {
                    let direct = self.site.direct(&self.folder).await;
                    let first = direct
                        .put_draft(&account(), &self.draft(), None, &metadata)
                        .await;
                    replacing = Some(first.unwrap().key);
                }
                let put = DraftPut {
                    draft: self.draft(),
                    replacing,
                    metadata,
                };
                (PendingOpKind::MailDraftPut, stored(&put))
            }
            Verb::FolderCreate => {
                let create = MailboxChange::Create {
                    name: self.made_name(),
                    parent: None,
                };
                (PendingOpKind::MailboxEdit, stored(&create))
            }
            Verb::FolderRename => {
                let rename = MailboxChange::Update {
                    target: self.other.clone(),
                    seen: place,
                    name: self.made_name(),
                    parent: None,
                };
                (PendingOpKind::MailboxEdit, stored(&rename))
            }
            Verb::FolderDelete | Verb::FolderTreeDelete => {
                let delete = MailboxChange::Delete {
                    target: self.other.clone(),
                };
                (PendingOpKind::MailboxEdit, stored(&delete))
            }
            Verb::LabelDelete | Verb::LabelDeleteSecond => {
                let delete = LabelChange::Delete {
                    target: LabelId::Keyword(label()),
                };
                (PendingOpKind::MailLabelEdit, stored(&delete))
            }
        }
    }

    /// The name a created or renamed folder gets.
    pub(super) fn made_name(&self) -> String {
        format!("Made {}", self.message_id.replace(['@', '.'], " "))
    }

    async fn name_of(&self, id: &MailboxId) -> String {
        let folders = self.folders().await;
        let found = folders.into_iter().find(|folder| folder.id == *id);
        found.expect("the scratch folder is listed").name
    }

    /// Checks that the server made `verb`'s change, then undoes it as another client.
    #[allow(
        clippy::cognitive_complexity,
        reason = "one match with an arm per verb, each the check and undo of that verb's change"
    )]
    pub(super) async fn undo(&self, verb: Verb, key: &ProviderKey, name: &str) {
        match verb {
            Verb::Flag | Verb::FlagAndUnflag => {
                let copy = self.only(&self.folder).await;
                assert!(copy.keywords.contains(&flagged()), "the server flagged it");
                self.edit(MailEdit::set_flagged(copy.id.key().clone(), false))
                    .await;
            }
            Verb::Move | Verb::ReportMove => {
                let copy = self.only(&self.other).await;
                let back = MailEdit::move_to(copy.id.key().clone(), self.folder.clone());
                self.edit(back).await;
            }
            Verb::Delete => {
                self.site.undelete(key).await;
            }
            Verb::DeleteRemoval => {
                assert!(self.left_by_a_delete().await.is_empty(), "it is gone");
            }
            Verb::Report => {
                let copy = self.only(&self.folder).await;
                let junk = Keyword::system(SystemKeyword::Junk);
                assert!(copy.keywords.contains(&junk), "the server marked it");
                self.edit(MailEdit::SetKeywords {
                    target: copy.id.key().clone(),
                    add: std::collections::BTreeSet::new(),
                    remove: std::iter::once(junk).collect(),
                })
                .await;
            }
            Verb::DraftSave | Verb::DraftSaveAgain => {
                let drafts = self.role(&MailboxRole::Drafts).await;
                assert_eq!(self.copies(&drafts).await.len(), 1, "the server stored it");
            }
            Verb::FolderCreate => {
                let made = self.named(&self.made_name()).await.expect("it was made");
                self.edit_folder(MailboxEdit::Delete { target: made }).await;
            }
            Verb::FolderRename => {
                let target = self.named(&self.made_name()).await.expect("it was renamed");
                self.edit_folder(MailboxEdit::Update {
                    target,
                    name: name.to_owned(),
                    parent: None,
                })
                .await;
            }
            Verb::FolderDelete | Verb::FolderTreeDelete => {
                assert_eq!(self.named(name).await, None, "the server deleted it");
                self.edit_folder(MailboxEdit::create(name.to_owned(), None))
                    .await;
            }
            Verb::LabelDelete | Verb::LabelDeleteSecond => {
                let copy = self.only(&self.folder).await;
                assert!(!copy.keywords.contains(&label()), "the server took it off");
                self.set_label(copy.id.key().clone()).await;
            }
        }
    }

    pub(super) async fn set_label(&self, target: ProviderKey) {
        self.edit(MailEdit::SetKeywords {
            target,
            add: std::iter::once(label()).collect(),
            remove: std::collections::BTreeSet::new(),
        })
        .await;
    }

    /// Whether what the other client left is still there, and nothing was made twice.
    pub(super) async fn stands(&self, verb: Verb, name: &str) -> bool {
        match verb {
            Verb::Flag | Verb::FlagAndUnflag => {
                !self.only(&self.folder).await.keywords.contains(&flagged())
            }
            Verb::Move | Verb::ReportMove => {
                self.copies(&self.folder).await.len() == 1
                    && self.copies(&self.other).await.is_empty()
            }
            Verb::Delete => self.left_by_a_delete().await.len() == usize::from(S::UNDELETES),
            Verb::DeleteRemoval => self.left_by_a_delete().await.is_empty(),
            Verb::Report => {
                let copy = self.only(&self.folder).await;
                !copy
                    .keywords
                    .contains(&Keyword::system(SystemKeyword::Junk))
            }
            Verb::DraftSave | Verb::DraftSaveAgain => {
                let drafts = self.role(&MailboxRole::Drafts).await;
                self.copies(&drafts).await.len() == 1
            }
            Verb::FolderCreate => self.named(&self.made_name()).await.is_none(),
            Verb::FolderRename => {
                self.named(name).await.is_some() && self.named(&self.made_name()).await.is_none()
            }
            Verb::FolderDelete | Verb::FolderTreeDelete => self.named(name).await.is_some(),
            Verb::LabelDelete | Verb::LabelDeleteSecond => {
                self.only(&self.folder).await.keywords.contains(&label())
            }
        }
    }

    /// Removes everything the case made, whatever became of it.
    pub(super) async fn clear(&self, names: &[String]) {
        let direct = self.site.direct(&self.folder).await;
        if let Some(drafts) = self
            .folders()
            .await
            .into_iter()
            .find(|m| m.role == Some(MailboxRole::Drafts))
        {
            for copy in self.copies(&drafts.id).await {
                let _ = direct.delete_draft(&account(), copy.id.key()).await;
            }
        }
        for name in names {
            if let Some(target) = self.named(name).await {
                let _ = direct
                    .edit_mailbox(&account(), &MailboxEdit::Delete { target })
                    .await;
            }
        }
    }
}
