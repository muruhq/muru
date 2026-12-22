//! Request filters (section 11.2, ADR 0148) as a snapshot carries them.
//! What they mean is `muru_common::filters`, which the controller has as
//! well.

use std::time::Duration;

use muru_common::filters::{Entry, Filter};
use muru_common::patterns::Pattern;
use muru_proto::edge::v1 as pb;

/// Filters as a snapshot carries them.
pub fn to_messages(filters: &[Filter]) -> Vec<pb::RequestFilter> {
    let texts = |entries: &[Entry]| -> Vec<String> {
        entries.iter().map(|entry| entry.text.clone()).collect()
    };

    filters
        .iter()
        .map(|filter| pb::RequestFilter {
            name: filter.name.clone(),
            paths: filter.paths.iter().map(Pattern::text).collect(),
            exact: filter.exact,
            client_classes: filter.client_classes.clone(),
            hosts: filter.hosts.clone(),
            methods: filter.methods.clone(),
            apps: filter.apps.clone(),
            virtual_hosts: filter.virtual_hosts.clone(),
            groups: filter.groups.clone(),
            statuses: filter
                .status
                .iter()
                .map(|range| pb::StatusRange {
                    first: u32::from(*range.start()),
                    last: u32::from(*range.end()),
                })
                .collect(),
            slower_than_ms: filter.slower_than.map(|time| time.as_millis() as u64),
            reasons: filter.reasons.clone(),
            websocket_closes: filter.websocket_close.clone(),
            any_of: texts(&filter.any_of),
            all_of: texts(&filter.all_of),
            none_of: texts(&filter.none_of),
        })
        .collect()
}

/// The filters a snapshot carries, checked where they were written. One
/// with a part that does not read, which a snapshot of a later version
/// may have, is left out whole, so that it is a name nothing defines and
/// not a filter that matches more than it was written to.
pub fn from_messages(messages: &[pb::RequestFilter]) -> Vec<Filter> {
    messages.iter().filter_map(from_message).collect()
}

fn from_message(message: &pb::RequestFilter) -> Option<Filter> {
    let entries = |texts: &[String]| -> Option<Vec<Entry>> {
        texts.iter().map(|text| Entry::parse(text).ok()).collect()
    };

    Some(Filter {
        name: message.name.clone(),
        paths: message
            .paths
            .iter()
            .map(|path| Pattern::parse(path).ok())
            .collect::<Option<_>>()?,
        exact: message.exact,
        methods: message.methods.clone(),
        hosts: message.hosts.clone(),
        client_classes: message.client_classes.clone(),
        apps: message.apps.clone(),
        virtual_hosts: message.virtual_hosts.clone(),
        groups: message.groups.clone(),
        status: message
            .statuses
            .iter()
            .map(|range| Some(u16::try_from(range.first).ok()?..=u16::try_from(range.last).ok()?))
            .collect::<Option<_>>()?,
        slower_than: message.slower_than_ms.map(Duration::from_millis),
        reasons: message.reasons.clone(),
        websocket_close: message.websocket_closes.clone(),
        any_of: entries(&message.any_of)?,
        all_of: entries(&message.all_of)?,
        none_of: entries(&message.none_of)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_filter_comes_back_from_a_snapshot_as_it_was() {
        let entry = |text: &str| Entry::parse(text).expect("an entry");
        let filter = Filter {
            name: "noise".to_owned(),
            paths: vec![Pattern::parse("/sites/*/live").expect("a pattern")],
            exact: true,
            methods: vec!["GET".to_owned()],
            hosts: vec!["shop.example.com".to_owned()],
            client_classes: vec!["bots".to_owned()],
            apps: vec!["shop".to_owned()],
            virtual_hosts: vec!["main".to_owned()],
            groups: vec!["api".to_owned()],
            status: vec![404..=404, 500..=503],
            slower_than: Some(Duration::from_millis(1500)),
            reasons: vec!["queue_timeout".to_owned()],
            websocket_close: vec!["abnormal".to_owned()],
            any_of: vec![entry("slow:250ms"), entry("path:/api")],
            all_of: vec![entry("errors")],
            none_of: vec![entry("probes")],
        };
        let mut messages = to_messages(std::slice::from_ref(&filter));
        assert_eq!(from_messages(&messages), [filter]);

        messages[0].any_of = vec!["later:thing".to_owned()];
        assert!(from_messages(&messages).is_empty());
    }
}
