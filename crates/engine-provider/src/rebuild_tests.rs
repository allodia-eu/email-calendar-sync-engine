//! Offline tests for [`MessageRebuilder`](crate::MessageRebuilder) and its answer.

use super::*;

#[test]
fn no_adapter_rebuilds_a_message_source_unless_it_says_so() {
    let direct = FakeJmap {
        info: ConnectionInfo::new(Capabilities::none().with_mail()),
    };
    let boxed: Box<dyn Provider> = Box::new(FakeJmap {
        info: ConnectionInfo::new(Capabilities::none().with_mail()),
    });
    assert!(direct.message_rebuilder().is_none());
    assert!(boxed.message_rebuilder().is_none());
}

#[test]
fn a_rebuilt_source_says_what_it_left_out() {
    use crate::{LeftOut, RebuiltSource};

    let rebuilt = RebuiltSource::new(
        engine_core::raw::RawMime::new(b"Subject: x\r\n\r\n".to_vec()),
        vec![LeftOut::TransportHeaders, LeftOut::ItemAttachment],
    );
    assert_eq!(
        rebuilt.left_out(),
        [LeftOut::TransportHeaders, LeftOut::ItemAttachment]
    );
    assert_eq!(rebuilt.mime().as_bytes(), b"Subject: x\r\n\r\n");
    assert_eq!(rebuilt.into_mime().len(), 14);
    assert_eq!(
        LeftOut::ReferenceAttachment.as_str(),
        "reference_attachment"
    );
    assert_eq!(LeftOut::TransportHeaders.as_str(), "transport_headers");
    assert_eq!(LeftOut::ItemAttachment.as_str(), "item_attachment");
}
