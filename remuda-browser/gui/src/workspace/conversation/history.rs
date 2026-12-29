//! Newest-first entry and incremental reads for one conversation history.
use super::inbox::{
    ConversationSources, Coverage, Failure, HistoryCursor, HistoryDirection, Inbox, InboxSource,
    Message, Page, PageMove, Reply, Request, Selection, SessionHistoryScope, SessionHistorySource,
    TopicSummary, WorkspaceHistory, WorkspaceInboxOp,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Direction {
    Recent,
    RefreshRecent,
    Older,
    Newer,
}

#[derive(Clone)]
pub(super) enum Cursor {
    Unloaded,
    Seek {
        before: Option<u64>,
        newest: Option<u64>,
    },
    Forward {
        older: Vec<Option<u64>>,
        tail: Option<u64>,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Read {
    direction: Direction,
    query: Query,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Query {
    Seek {
        before: Option<u64>,
        after: Option<u64>,
    },
    Forward {
        after: Option<u64>,
    },
}

pub(super) struct Batch {
    pub(super) direction: Direction,
    pub(super) messages: Vec<Message>,
    pub(super) topics: Vec<TopicSummary>,
    pub(super) thread_unread_count: Option<usize>,
    cursor: Cursor,
    more_newer: bool,
}

impl Batch {
    pub(super) fn more_newer(&self) -> bool {
        self.more_newer
    }
}

impl Cursor {
    pub(super) fn read(&self, near_top: bool) -> Read {
        use Direction::*;
        let (direction, query) = match self {
            Self::Unloaded => (
                Recent,
                Query::Seek {
                    before: None,
                    after: None,
                },
            ),
            Self::Seek {
                before: Some(before),
                ..
            } if near_top => (
                Older,
                Query::Seek {
                    before: Some(*before),
                    after: None,
                },
            ),
            Self::Seek { newest, .. } => (
                Newer,
                Query::Seek {
                    before: None,
                    after: *newest,
                },
            ),
            Self::Forward { older, .. } if near_top && !older.is_empty() => (
                Older,
                Query::Forward {
                    after: older.last().copied().flatten(),
                },
            ),
            Self::Forward { tail, .. } => (Newer, Query::Forward { after: *tail }),
        };
        Read { direction, query }
    }

    pub(super) fn refresh_recent(&self) -> Option<Read> {
        matches!(self, Self::Seek { .. }).then_some(Read {
            direction: Direction::RefreshRecent,
            query: Query::Seek {
                before: None,
                after: None,
            },
        })
    }

    pub(super) fn has_older(&self) -> bool {
        match self {
            Self::Unloaded => false,
            Self::Seek { before, .. } => before.is_some(),
            Self::Forward { older, .. } => !older.is_empty(),
        }
    }

    pub(super) fn accept(&mut self, batch: &mut Batch) -> bool {
        let result = std::mem::replace(&mut batch.cursor, Self::Unloaded);
        match (batch.direction, self, result) {
            (Direction::RefreshRecent, _, _) => {}
            (
                Direction::Older,
                Self::Seek { before, .. },
                Self::Seek {
                    before: previous, ..
                },
            ) => {
                *before = previous;
            }
            (
                Direction::Newer,
                Self::Seek {
                    before: prior,
                    newest: tail,
                },
                Self::Seek { before, newest },
            ) => {
                if tail.is_none() {
                    *prior = before;
                }
                if newest.is_some() {
                    *tail = newest;
                }
            }
            (Direction::Older, Self::Forward { older, .. }, _) => {
                older.pop();
            }
            (Direction::Newer, Self::Forward { tail, .. }, Self::Forward { tail: latest, .. }) => {
                *tail = latest;
            }
            (_, slot, cursor) => *slot = cursor,
        }
        batch.more_newer
    }
}

impl Read {
    pub(super) fn recent() -> Self {
        Cursor::Unloaded.read(false)
    }

    pub(super) fn is_refresh_recent(self) -> bool {
        self.direction == Direction::RefreshRecent
    }

    #[cfg(test)]
    pub(super) fn execute(
        self,
        inbox: &dyn Inbox,
        selection: Option<&Selection>,
        thread: Option<&str>,
    ) -> Result<Batch, Failure> {
        self.execute_at(inbox, selection, thread, None)
    }

    pub(super) fn execute_at(
        self,
        inbox: &dyn Inbox,
        selection: Option<&Selection>,
        thread: Option<&str>,
        source: Option<&InboxSource>,
    ) -> Result<Batch, Failure> {
        // Threads include every participant visible to the operator, as in Archive.
        let selection = selection.filter(|_| thread.is_none());
        match self.query {
            Query::Seek { before, after } => {
                let request = Request::History {
                    thread_id: thread.map(str::to_owned),
                    before_seq: before,
                    after_seq: after,
                };
                match execute(request, inbox, selection, source) {
                    Ok(page) => Ok(Batch {
                        direction: self.direction,
                        cursor: Cursor::Seek {
                            before: page.previous_before_seq,
                            newest: page.newest_seq,
                        },
                        more_newer: after.is_some() && page.next_after_seq.is_some(),
                        messages: page.messages,
                        topics: page.topics,
                        thread_unread_count: page.thread_unread_count,
                    }),
                    Err(error)
                        if matches!(self.direction, Direction::Recent)
                            && error.history_unsupported() =>
                    {
                        read_forward(inbox, selection, thread, source, None, self.direction)
                    }
                    Err(error) => Err(error),
                }
            }
            Query::Forward { after } => {
                read_forward(inbox, selection, thread, source, after, self.direction)
            }
        }
    }
}

fn execute(
    request: Request,
    inbox: &dyn Inbox,
    selection: Option<&Selection>,
    source: Option<&InboxSource>,
) -> Result<Page, Failure> {
    let reply = match (source, selection) {
        (Some(source), _) => request.read_at(inbox, source, selection),
        (None, Some(selection)) => request.execute(inbox, selection),
        (None, None) => request.execute_archive(inbox),
    }?;
    match reply {
        Reply::Page(page) => Ok(page),
        _ => Err(Failure {
            message: "Invalid conversation history response.".into(),
            uncertain: false,
        }),
    }
}

fn read_forward(
    inbox: &dyn Inbox,
    selection: Option<&Selection>,
    thread: Option<&str>,
    source: Option<&InboxSource>,
    mut after: Option<u64>,
    direction: Direction,
) -> Result<Batch, Failure> {
    let mut older = Vec::new();
    let mut messages = Vec::new();
    let mut topics = Vec::new();
    loop {
        let request = match thread {
            Some(thread_id) => Request::Thread {
                thread_id: thread_id.to_owned(),
                after_seq: after,
                movement: PageMove::Current,
            },
            None => Request::Page(after, PageMove::Current),
        };
        let page = execute(request, inbox, selection, source)?;
        match direction {
            Direction::Newer => {
                messages.extend(page.messages);
                topics.extend(page.topics);
            }
            Direction::Recent | Direction::RefreshRecent | Direction::Older => {
                messages = page.messages;
                topics = page.topics;
            }
        }
        let next = page
            .next_after_seq
            .filter(|next| *next > after.unwrap_or(0));
        if matches!(direction, Direction::Older) || next.is_none() {
            if selection.is_some() && thread.is_none() && topics.is_empty() {
                let mut seen = std::collections::HashSet::new();
                topics = messages
                    .iter()
                    .filter(|message| {
                        message.receipt_of.is_none() && seen.insert(&message.thread_id)
                    })
                    .filter_map(|message| legacy_topic(inbox, &message.thread_id, source).ok())
                    .collect();
            }
            return Ok(Batch {
                direction,
                messages,
                topics,
                thread_unread_count: None,
                cursor: Cursor::Forward { older, tail: after },
                more_newer: false,
            });
        }
        older.push(after);
        after = next;
    }
}

// Older Butler nodes expose the chronological thread through Archive.
fn legacy_topic(
    inbox: &dyn Inbox,
    thread_id: &str,
    source: Option<&InboxSource>,
) -> Result<TopicSummary, Failure> {
    let mut summary = TopicSummary {
        thread_id: thread_id.to_owned(),
        root: None,
        first_visible: None,
        reply_anchor: None,
        reply_count: 0,
        last_reply_at: None,
        unread_count: None,
        source: source.cloned(),
    };
    let mut after = None;
    loop {
        let page = execute(
            Request::Thread {
                thread_id: thread_id.to_owned(),
                after_seq: after,
                movement: PageMove::Current,
            },
            inbox,
            None,
            source,
        )?;
        for message in page
            .messages
            .into_iter()
            .filter(|message| message.thread_id == thread_id && message.receipt_of.is_none())
        {
            if message.message_id == thread_id {
                summary.root = Some(message);
            } else {
                summary.reply_count += 1;
                summary.last_reply_at = Some(message.created_at);
            }
        }
        let Some(next) = page
            .next_after_seq
            .filter(|next| *next > after.unwrap_or(0))
        else {
            return Ok(summary);
        };
        after = Some(next);
    }
}

/// A conversation or operator-wide history can span multiple mailboxes.
/// Each mailbox keeps its own cursor and availability.
#[derive(Clone)]
pub(super) struct Sources {
    preferred: Option<InboxSource>,
    stores: Vec<Store>,
    more_newer: bool,
    continuation: Option<(Direction, Vec<String>)>,
}

#[derive(Clone)]
struct Store {
    source: InboxSource,
    cursor: Cursor,
    availability: Availability,
}

#[derive(Clone)]
enum Availability {
    Unknown,
    Ready,
    Failed(String),
}

impl Store {
    fn available(&self) -> bool {
        matches!(self.availability, Availability::Ready)
    }
}

impl Sources {
    pub(super) fn new(routes: ConversationSources) -> Self {
        Self {
            preferred: routes.preferred,
            stores: routes
                .all
                .into_iter()
                .map(|source| Store {
                    source,
                    cursor: Cursor::Unloaded,
                    availability: Availability::Unknown,
                })
                .collect(),
            more_newer: false,
            continuation: None,
        }
    }

    pub(super) fn preferred(&self) -> Option<(&InboxSource, bool)> {
        let source = self.preferred.as_ref()?;
        Some((
            source,
            self.stores
                .iter()
                .any(|store| store.source == *source && store.available()),
        ))
    }

    pub(super) fn legacy(&self) -> Option<(&InboxSource, bool)> {
        self.stores
            .first()
            .map(|store| (&store.source, store.available()))
    }

    pub(super) fn failure_status(&self) -> Option<String> {
        let unavailable = self
            .stores
            .iter()
            .filter(|store| !store.available())
            .count();
        match unavailable {
            0 => None,
            count if count == self.stores.len() => Some(
                self.preferred
                    .as_ref()
                    .and_then(|source| self.stores.iter().find(|store| &store.source == source))
                    .or_else(|| self.stores.first())
                    .and_then(|store| match &store.availability {
                        Availability::Failed(message) => Some(message.clone()),
                        _ => None,
                    })
                    .unwrap_or_else(|| "Conversation sources unavailable.".into()),
            ),
            _ => Some(
                "Some conversation sources are unavailable. Showing available and cached messages."
                    .into(),
            ),
        }
    }

    pub(super) fn has_older(&self) -> bool {
        self.stores.iter().any(|store| store.cursor.has_older())
    }

    pub(super) fn refresh_recent(&self) -> Option<Read> {
        self.stores
            .iter()
            .find_map(|store| store.cursor.refresh_recent())
    }

    pub(super) fn read(&self, near_top: bool) -> Read {
        Read {
            direction: if near_top {
                Direction::Older
            } else {
                Direction::Newer
            },
            query: Query::Seek {
                before: None,
                after: None,
            },
        }
    }

    pub(super) fn fetch_workspace(
        previous: Option<Self>,
        read: Read,
        inbox: &dyn Inbox,
        selection: Option<&Selection>,
    ) -> std::io::Result<(Self, Option<Batch>)> {
        let mut sources = previous.unwrap_or_else(|| {
            Self::new(ConversationSources {
                preferred: None,
                all: Vec::new(),
            })
        });
        if read.direction != Direction::Recent
            && sources
                .stores
                .iter()
                .any(|store| matches!(store.cursor, Cursor::Forward { .. }))
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "A forward history cursor needs its current mailbox path",
            ));
        }
        let (direction, only_sources) = match sources.continuation.take() {
            Some((direction, pending)) => (direction, Some(pending)),
            None => (read.direction, None),
        };
        let cursors = sources
            .stores
            .iter()
            .filter_map(|store| match store.cursor {
                Cursor::Seek { before, newest } => Some((
                    store.source.destination().to_owned(),
                    HistoryCursor {
                        loaded: true,
                        before_seq: before,
                        newest_seq: newest,
                    },
                )),
                _ => None,
            })
            .collect();
        let wire_direction = match direction {
            Direction::Recent => HistoryDirection::Recent,
            Direction::RefreshRecent => HistoryDirection::RefreshRecent,
            Direction::Older => HistoryDirection::Older,
            Direction::Newer => HistoryDirection::Newer,
        };
        let resuming = only_sources.is_some();
        let operation = match selection {
            Some(selection) => WorkspaceInboxOp::SessionHistory {
                target: SessionHistoryScope {
                    session: selection.name.clone(),
                    instance_id: selection.instance.clone(),
                    sources: sources
                        .stores
                        .iter()
                        .map(|store| {
                            (
                                store.source.destination().to_owned(),
                                SessionHistorySource {
                                    node: store.source.relative_node(selection),
                                },
                            )
                        })
                        .collect(),
                },
                direction: wire_direction,
                cursors,
                only_sources,
            },
            None => WorkspaceInboxOp::History {
                direction: wire_direction,
                cursors,
                only_sources,
            },
        };
        let workspace = WorkspaceHistory::load_partial(inbox, &operation)?;
        let available =
            sources.accept_workspace_sources(&workspace, direction, resuming, selection.is_some());
        let legacy = sources.fetch_matching(direction, inbox, selection, |source| {
            workspace.coverage.get(source.destination()) == Some(&Coverage::Legacy)
        });
        let more = workspace.more_newer
            || sources.continuation.is_some()
            || legacy.as_ref().is_some_and(Batch::more_newer);
        sources.more_newer = more;
        let mut page = workspace.into_page_with(|destination| {
            selection.and_then(|_| {
                sources
                    .stores
                    .iter()
                    .find(|store| store.source.destination() == destination)
                    .map(|store| store.source.clone())
            })
        });
        let any_available = available || legacy.is_some();
        if let Some(legacy) = legacy {
            page.messages.extend(legacy.messages);
            page.topics.extend(legacy.topics);
        }
        let batch = (any_available || more).then_some(Batch {
            direction,
            messages: page.messages,
            topics: page.topics,
            thread_unread_count: None,
            cursor: Cursor::Unloaded,
            more_newer: more,
        });
        Ok((sources, batch))
    }

    fn accept_workspace_sources(
        &mut self,
        page: &WorkspaceHistory,
        direction: Direction,
        resuming: bool,
        preserve_scope: bool,
    ) -> bool {
        if !resuming {
            self.stores
                .retain(|store| page.coverage.contains_key(store.source.destination()));
        }
        let mut deferred = Vec::new();
        let mut any_available = false;
        for (destination, status) in &page.coverage {
            let source = page.source(destination.clone());
            let index = self
                .stores
                .iter()
                .position(|store| store.source.destination() == destination)
                .unwrap_or(self.stores.len());
            if index == self.stores.len() {
                self.stores.push(Store {
                    source: source.clone(),
                    cursor: Cursor::Unloaded,
                    availability: Availability::Unknown,
                });
            }
            let store = &mut self.stores[index];
            if !preserve_scope {
                store.source = source;
            }
            if let Some(cursor) = page.cursors.get(destination) {
                store.cursor = Cursor::Seek {
                    before: cursor.before_seq,
                    newest: cursor.newest_seq,
                };
            }
            match status {
                Coverage::Ok => {
                    store.availability = Availability::Ready;
                    any_available = true;
                }
                Coverage::Unchanged | Coverage::Legacy => {}
                Coverage::Deferred => deferred.push(destination.clone()),
                _ => {
                    store.availability =
                        Availability::Failed("Conversation source unavailable.".into())
                }
            }
        }
        if !deferred.is_empty() {
            self.continuation = Some((direction, deferred));
        }
        any_available
    }

    pub(super) fn fetch(
        &mut self,
        read: Read,
        inbox: &dyn Inbox,
        selection: Option<&Selection>,
    ) -> Option<Batch> {
        self.fetch_matching(read.direction, inbox, selection, |_| true)
    }

    fn fetch_matching(
        &mut self,
        direction: Direction,
        inbox: &dyn Inbox,
        selection: Option<&Selection>,
        eligible: impl Fn(&InboxSource) -> bool,
    ) -> Option<Batch> {
        let outcomes = std::thread::scope(|scope| {
            let handles: Vec<_> = self
                .stores
                .iter()
                .enumerate()
                .filter(|(_, store)| eligible(&store.source))
                .filter_map(|(index, store)| {
                    let read = match direction {
                        Direction::Recent => Read::recent(),
                        Direction::RefreshRecent => store.cursor.refresh_recent()?,
                        Direction::Older if store.cursor.has_older() => store.cursor.read(true),
                        Direction::Older => return None,
                        Direction::Newer => store.cursor.read(false),
                    };
                    Some((
                        index,
                        scope.spawn(move || {
                            read.execute_at(inbox, selection, None, Some(&store.source))
                        }),
                    ))
                })
                .collect();
            handles
                .into_iter()
                .map(|(index, handle)| {
                    let result = handle.join().unwrap_or_else(|_| {
                        Err(Failure {
                            message: "Conversation source stopped while reading.".into(),
                            uncertain: false,
                        })
                    });
                    (index, result)
                })
                .collect::<Vec<_>>()
        });
        let mut messages = Vec::new();
        let mut topics = Vec::new();
        let mut any_available = false;
        if direction != Direction::RefreshRecent {
            self.more_newer = false;
        }
        for (index, result) in outcomes {
            let store = &mut self.stores[index];
            match result {
                Ok(mut batch) => {
                    store.availability = Availability::Ready;
                    any_available = true;
                    self.more_newer |= store.cursor.accept(&mut batch);
                    messages.extend(batch.messages);
                    topics.extend(batch.topics);
                }
                Err(error) => store.availability = Availability::Failed(error.message),
            }
        }
        any_available.then_some(Batch {
            direction,
            messages,
            topics,
            thread_unread_count: None,
            cursor: Cursor::Unloaded,
            more_newer: self.more_newer,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use remuda_core::{protocol::Response, workspace::inbox::InboxOp};

    #[test]
    fn workspace_history_resumes_only_the_deferred_sources() {
        #[derive(Default)]
        struct Composed(std::sync::Mutex<Vec<Option<Vec<String>>>>);
        impl Inbox for Composed {
            fn supports(&self, _: &Selection) -> bool {
                true
            }
            fn request(&self, _: InboxOp) -> std::io::Result<Response> {
                panic!("overview used the old mailbox path")
            }
            fn workspace_inbox(&self, op: &WorkspaceInboxOp) -> std::io::Result<Response> {
                let WorkspaceInboxOp::History {
                    only_sources,
                    direction: HistoryDirection::Recent,
                    ..
                } = op
                else {
                    panic!("expected recent workspace history")
                };
                self.0.lock().unwrap().push(only_sources.clone());
                let value = if only_sources.is_none() {
                    serde_json::json!({"messages":[], "topics":[], "cursors":{"a":{"loaded":true,"before_seq":7,"newest_seq":9}},
                        "coverage":{"a":"ok","b":"deferred"}, "more_newer":false, "default_home":"a"})
                } else {
                    serde_json::json!({"messages":[], "topics":[], "cursors":{"b":{"loaded":true,"before_seq":40,"newest_seq":45}},
                        "coverage":{"b":"ok"}, "more_newer":false, "default_home":"a"})
                };
                Ok(Response::Value(value.to_string()))
            }
        }
        let inbox = Composed::default();
        let (sources, first) =
            Sources::fetch_workspace(None, Read::recent(), &inbox, None).unwrap();
        assert!(first.unwrap().more_newer());
        let follow = sources.read(false);
        let (completed, last) =
            Sources::fetch_workspace(Some(sources), follow, &inbox, None).unwrap();
        assert!(!last.unwrap().more_newer());
        assert!(completed.has_older());
        assert_eq!(*inbox.0.lock().unwrap(), [None, Some(vec!["b".into()])]);
        assert_eq!(completed.stores.len(), 2);
        assert!(completed.failure_status().is_none());
    }

    #[test]
    fn composed_session_history_keeps_existing_write_preference_and_relative_peer() {
        struct Selected;
        impl Inbox for Selected {
            fn supports(&self, _: &Selection) -> bool {
                true
            }
            fn request(&self, _: InboxOp) -> std::io::Result<Response> {
                panic!("legacy route used")
            }
            fn routes(&self) -> std::io::Result<super::super::inbox::InboxRoutes> {
                Ok(super::super::inbox::InboxRoutes {
                    local_home: Some("home".into()),
                    legacy_home: Some("legacy".into()),
                    destinations: vec!["peer".into(), "legacy".into(), "home".into()],
                    prefer_node_inbox: true,
                    ..Default::default()
                })
            }
            fn workspace_inbox(&self, op: &WorkspaceInboxOp) -> std::io::Result<Response> {
                let WorkspaceInboxOp::SessionHistory { target, .. } = op else {
                    panic!("expected exact selected scope")
                };
                assert_eq!(target.session, "agent");
                assert_eq!(target.instance_id, "instance");
                assert_eq!(target.sources["legacy"].node.as_deref(), Some("peer"));
                assert_eq!(target.sources["peer"].node, None);
                let row = serde_json::json!({"message_id":"same", "thread_id":"same",
                    "from":{"alias":"agent"}, "subject":"Subject", "created_at":"2026-12-23T02:00:00Z",
                    "text":"Reply", "is_read":false});
                Ok(Response::Value(
                    serde_json::json!({"messages":[{"source":"legacy","message":row}],
                    "topics":[], "coverage":{"peer":"ok","legacy":"ok","home":"unavailable"},
                    "cursors":{"legacy":{"loaded":true,"newest_seq":40}},
                    "more_newer":false, "default_home":"other"})
                    .to_string(),
                ))
            }
        }
        let selection = Selection {
            name: "agent".into(),
            instance: "instance".into(),
            peer: Some("peer".into()),
        };
        let (routes, _) =
            ConversationSources::discover_session_history(&Selected, &selection).unwrap();
        let initial = Sources::new(routes.unwrap());
        let (sources, batch) =
            Sources::fetch_workspace(Some(initial), Read::recent(), &Selected, Some(&selection))
                .unwrap();
        let (preferred, ready) = sources.preferred().unwrap();
        assert!(ready);
        assert_eq!(preferred.destination(), "peer");
        let message = batch.unwrap().messages.remove(0);
        assert_eq!(message.storage_node(), Some("legacy"));
        assert_eq!(
            message.source.unwrap().relative_node(&selection).as_deref(),
            Some("peer")
        );
    }

    struct OldInbox;

    impl Inbox for OldInbox {
        fn supports(&self, _: &Selection) -> bool {
            true
        }

        fn request(&self, op: InboxOp) -> std::io::Result<Response> {
            let (id, thread, next) = match op {
                InboxOp::History { .. } => {
                    return Ok(Response::Error("unknown operator mail request".into()));
                }
                InboxOp::List {
                    after_seq: None, ..
                }
                | InboxOp::Archive {
                    thread_id: Some(_),
                    after_seq: None,
                    ..
                } => ("topic", "topic", Some(42)),
                InboxOp::List {
                    after_seq: Some(42),
                    ..
                }
                | InboxOp::Archive {
                    thread_id: Some(_),
                    after_seq: Some(42),
                    ..
                } => ("reply", "topic", None),
                InboxOp::Archive {
                    after_seq: None, ..
                } => ("old", "old", Some(42)),
                InboxOp::Archive {
                    after_seq: Some(42),
                    ..
                } => ("recent", "recent", None),
                _ => panic!("unexpected request"),
            };
            Ok(Response::Value(
                serde_json::json!({
                    "messages": [{
                        "message_id": id,
                        "thread_id": thread,
                        "from": {"alias": "agent"},
                        "subject": id,
                        "created_at": if id == "reply" { "2026-12-04T12:30:00Z" } else { "2026-12-04T12:00:00Z" },
                        "text": if id == "topic" { "Original message\nSecond line" } else { id },
                        "is_read": true,
                    }],
                    "next_after_seq": next,
                })
                .to_string(),
            ))
        }
    }

    #[test]
    fn mailbox_history_uses_independent_cursors_and_keeps_partial_results() {
        use crate::workspace::conversation::inbox::InboxRoutes;
        use std::sync::{
            atomic::{AtomicBool, Ordering},
            Mutex,
        };

        #[derive(Default)]
        struct Mailboxes {
            offline: AtomicBool,
            reads: Mutex<Vec<(String, Option<u64>)>>,
        }

        impl Inbox for Mailboxes {
            fn supports(&self, _: &Selection) -> bool {
                true
            }

            fn request(&self, _: InboxOp) -> std::io::Result<Response> {
                panic!("a scoped mailbox lookup fell back to the default port")
            }

            fn routes(&self) -> std::io::Result<InboxRoutes> {
                Ok(InboxRoutes {
                    local_home: Some("m1".into()),
                    destinations: vec!["m1".into(), "m2".into()],
                    ..InboxRoutes::default()
                })
            }

            fn request_at(
                &self,
                target: &str,
                operation: InboxOp,
                request_id: Option<&str>,
            ) -> std::io::Result<Response> {
                let InboxOp::History {
                    session: None,
                    instance_id: None,
                    node: None,
                    thread_id: None,
                    before_seq: None,
                    after_seq,
                } = operation
                else {
                    panic!("mailbox history was accidentally narrowed to a session");
                };
                assert!(request_id.is_none());
                self.reads.lock().unwrap().push((target.into(), after_seq));
                if target == "m2" && self.offline.load(Ordering::Relaxed) {
                    return Err(std::io::Error::other("mailbox disconnected"));
                }
                Ok(Response::Value(
                    serde_json::json!({
                        "messages": [{
                            "message_id": "same-id", "thread_id": "same-id",
                            "from": {"alias": "agent"},
                            "subject": "Topic", "created_at": "2026-12-05T00:00:00Z",
                            "text": "Body", "is_read": false,
                        }],
                        "newest_seq": if target == "m1" { 10 } else { 30 },
                    })
                    .to_string(),
                ))
            }
        }

        let inbox = Mailboxes::default();
        let mut sources = Sources::new(
            ConversationSources::discover_mailboxes(&inbox, &[])
                .unwrap()
                .unwrap(),
        );
        let initial = sources.fetch(Read::recent(), &inbox, None).unwrap();
        let [left, right] = &initial.messages[..] else {
            panic!("one row expected from each mailbox");
        };
        assert_eq!(left.thread_id, right.thread_id);
        assert!(!left.same_thread(right));
        assert_eq!(left.storage_node(), Some("m1"));
        assert_eq!(right.storage_node(), Some("m2"));
        assert!(sources.failure_status().is_none());

        inbox.offline.store(true, Ordering::Relaxed);
        let partial = sources.fetch(sources.read(false), &inbox, None).unwrap();
        assert_eq!(partial.messages.len(), 1);
        assert_eq!(partial.messages[0].storage_node(), Some("m1"));
        assert!(sources.failure_status().is_some());

        inbox.offline.store(false, Ordering::Relaxed);
        let recovered = sources.fetch(sources.read(false), &inbox, None).unwrap();
        assert_eq!(recovered.messages.len(), 2);
        assert!(sources.failure_status().is_none());
        let reads = inbox.reads.into_inner().unwrap();
        for (node, cursor) in [("m1", Some(10)), ("m2", Some(30))] {
            assert_eq!(
                reads
                    .iter()
                    .filter(|(target, after)| target == node && *after == cursor)
                    .count(),
                2,
            );
        }
    }

    #[test]
    fn refreshing_the_recent_page_keeps_both_existing_cursor_boundaries() {
        let mut cursor = Cursor::Seek {
            before: Some(7),
            newest: Some(30),
        };
        let refresh = cursor.refresh_recent().unwrap();
        assert!(refresh.is_refresh_recent());
        let mut batch = Batch {
            direction: refresh.direction,
            messages: Vec::new(),
            topics: Vec::new(),
            thread_unread_count: None,
            cursor: Cursor::Seek {
                before: Some(22),
                newest: Some(41),
            },
            more_newer: false,
        };
        assert!(!cursor.accept(&mut batch));
        assert!(matches!(
            cursor.read(true).query,
            Query::Seek {
                before: Some(7),
                after: None
            }
        ));
        assert!(matches!(
            cursor.read(false).query,
            Query::Seek {
                before: None,
                after: Some(30)
            }
        ));
        assert!(Cursor::Forward {
            older: vec![],
            tail: Some(30)
        }
        .refresh_recent()
        .is_none());
    }

    #[test]
    fn timeline_redraws_for_changed_topic_metadata_only() {
        use super::super::Timeline;

        let batch = |reply_count| Batch {
            direction: Direction::Newer,
            messages: Vec::new(),
            topics: vec![TopicSummary {
                thread_id: "topic".into(),
                root: None,
                first_visible: None,
                reply_anchor: None,
                reply_count,
                last_reply_at: None,
                unread_count: None,
                source: None,
            }],
            thread_unread_count: None,
            cursor: Cursor::Unloaded,
            more_newer: false,
        };
        let mut timeline = Timeline::new(None);
        assert!(timeline.accept(batch(1)));
        assert!(!timeline.accept(batch(1)));
        assert!(timeline.accept(batch(2)));
        assert!(!timeline.accept(batch(2)));
    }

    #[test]
    fn legacy_history_reads_the_root_and_last_reply_outside_the_latest_page() {
        let selection = Selection {
            peer: None,
            name: "agent".into(),
            instance: "instance".into(),
        };
        let batch = Read::recent()
            .execute(&OldInbox, Some(&selection), None)
            .unwrap_or_else(|error| panic!("{}", error.message));
        assert_eq!(batch.messages[0].message_id, "reply");
        let topic = &batch.topics[0];
        assert_eq!(
            topic.root.as_ref().unwrap().text,
            "Original message\nSecond line"
        );
        assert_eq!(topic.reply_count, 1);
        assert_eq!(topic.last_reply_at.as_deref(), Some("2026-12-04T12:30:00Z"));
    }

    #[test]
    fn legacy_history_enters_on_the_latest_page_and_keeps_the_older_cursor() {
        let mut cursor = Cursor::Unloaded;
        let mut batch = cursor
            .read(false)
            .execute(&OldInbox, None, None)
            .unwrap_or_else(|error| panic!("{}", error.message));
        assert_eq!(batch.messages[0].message_id, "recent");
        cursor.accept(&mut batch);
        assert!(cursor.has_older());
        let mut batch = cursor
            .read(true)
            .execute(&OldInbox, None, None)
            .unwrap_or_else(|error| panic!("{}", error.message));
        assert_eq!(batch.messages[0].message_id, "old");
        cursor.accept(&mut batch);
        assert!(!cursor.has_older());
    }
}

#[cfg(test)]
mod mixed_sources {
    use super::*;
    use remuda_core::{protocol::Response, workspace::inbox::InboxOp};
    use std::{io, sync::Mutex};

    #[derive(Default)]
    struct Mixed(Mutex<Vec<(String, Option<u64>)>>);

    fn message(text: &str) -> serde_json::Value {
        serde_json::json!({
            "message_id": "same", "thread_id": "same", "from": {"alias": "agent"},
            "subject": "Subject", "created_at": "2026-12-23T02:00:00Z",
            "text": text, "is_read": false
        })
    }

    impl Inbox for Mixed {
        fn request(&self, _: InboxOp) -> io::Result<Response> {
            panic!("history must remain pinned");
        }

        fn supports(&self, _: &Selection) -> bool {
            true
        }

        fn request_at(
            &self,
            source: &str,
            op: InboxOp,
            request_id: Option<&str>,
        ) -> io::Result<Response> {
            let InboxOp::History {
                before_seq,
                thread_id: None,
                ..
            } = op
            else {
                panic!("unexpected legacy read: {op:?}");
            };
            assert_eq!((source, request_id), ("legacy", None));
            self.0.lock().unwrap().push((source.to_owned(), before_seq));
            Ok(Response::Value(
                serde_json::json!({
                    "messages": [message("legacy")], "newest_seq": 10,
                    "previous_before_seq": 5
                })
                .to_string(),
            ))
        }

        fn workspace_inbox(&self, op: &WorkspaceInboxOp) -> io::Result<Response> {
            let WorkspaceInboxOp::History {
                direction, cursors, ..
            } = op
            else {
                panic!("unexpected workspace read: {op:?}");
            };
            let expected = match direction {
                HistoryDirection::Recent => 9,
                HistoryDirection::Older => {
                    assert_eq!(cursors["current"].before_seq, Some(9));
                    assert_eq!(cursors["legacy"].before_seq, Some(5));
                    7
                }
                _ => panic!("unexpected movement"),
            };
            Ok(Response::Value(serde_json::json!({
                "messages": [{"source":"current","message":message("current")}],
                "topics": [], "coverage": {"current":"ok","legacy":"legacy","slow":"unavailable"},
                "default_home":"current",
                "cursors":{"current":{"loaded":true,"before_seq":expected,"newest_seq":11}},
                "more_newer": false
            }).to_string()))
        }
    }

    #[test]
    fn history_keeps_the_modern_page_and_reads_only_the_legacy_source() {
        let port = Mixed::default();
        let (sources, initial) =
            Sources::fetch_workspace(None, Read::recent(), &port, None).unwrap();
        let read_older = sources.read(true);
        let (_, older) = Sources::fetch_workspace(Some(sources), read_older, &port, None).unwrap();
        for page in [initial.unwrap(), older.unwrap()] {
            assert_eq!(page.messages.len(), 2);
            assert!(page.messages.iter().all(|message| !message.is_read));
            for name in ["current", "legacy"] {
                assert!(page
                    .messages
                    .iter()
                    .any(|message| message.storage_node() == Some(name) && message.text == name));
            }
        }
        assert_eq!(
            *port.0.lock().unwrap(),
            [("legacy".into(), None), ("legacy".into(), Some(5))]
        );
    }
}
