//! What the servers' part of a page makes of an adapter that does not answer as it is asked to.
//! The pages themselves are tested where there is an adapter that lists (`provider-jmap`).

use engine_search::{AnsweredBy, Onward, Reach, SourceCoverage, SourceRows};
use futures_util::FutureExt as _;

use super::*;

/// An account that answers for fewer or more mailboxes than it is asked for.
struct Miscounted(usize);

impl Account for Miscounted {
    fn info(&self) -> AccountInfo {
        AccountInfo {
            account: "a".try_into().unwrap(),
        }
    }

    fn mail_queries(&self) -> Option<&dyn MailQueries> {
        Some(self)
    }
}

#[async_trait]
impl MailQueries for Miscounted {
    async fn page(&self, _: &MailList, _: u32, _: u32) -> ProviderResult<ListPage> {
        unreachable!("a list is not read by position")
    }

    async fn page_after(
        &self,
        _: &[ListPlace],
        _: NonZeroU32,
        _: TieBound,
    ) -> Vec<ProviderResult<SourceAnswer>> {
        let empty = SourceRows {
            entries: Vec::new(),
            more: false,
            reach: Reach::Whole,
            by: AnsweredBy::Server,
            total: None,
            unplaced: Vec::new(),
        };
        let answer = |_| Ok(SourceAnswer::Rows(empty.clone()));
        (0..self.0).map(answer).collect()
    }
}

#[test]
fn an_adapter_that_does_not_answer_for_each_mailbox_fails_for_all_of_them() {
    let sources = ["archive", "inbox"]
        .map(|id| MailSource::new("a".try_into().unwrap(), id.try_into().unwrap()));
    let query = MailListQuery::newest(sources);
    let request = PageRequest::first(NonZeroU32::MIN, "2026-04-01T12:00:00Z".parse().unwrap());
    let ask = |answers: usize| {
        let account = Miscounted(answers);
        let page = query_page(&[&account], &query, &request, TieBound::default())
            .now_or_never()
            .expect("nothing here waits");
        page.unwrap()
    };
    for answers in [0, 1, 3] {
        let page = ask(answers);
        let failed = SourceCoverage::Unavailable(Unavailable::Failed {
            class: FailureClass::Permanent,
            retry_after: None,
        });
        assert!(page.coverage.values().all(|c| *c == failed), "{page:?}");
        assert_eq!(page.onward, Onward::Blocked, "and is not asked again");
    }
    assert_eq!(ask(2).onward, Onward::Ended);
}
