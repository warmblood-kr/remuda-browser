use remuda_client_core::attention::{self, Observations};
use remuda_core::{
    protocol::{Request, Response},
    workspace::{catalog::Selection, events::Page},
};
use std::{
    io,
    sync::mpsc::{self, Receiver},
    time::{Duration, Instant},
};

const POLL_INTERVAL: Duration = Duration::from_secs(3);
pub(super) const REQUEST_TIMEOUT: Duration = Duration::from_millis(950);

type Source = Option<String>;

#[derive(Default)]
pub(super) struct Attention {
    observations: Observations,
    in_flight: Option<Receiver<(Source, Instant, Option<Page>)>>,
    last_poll: Option<(Source, Instant)>,
}

impl Attention {
    pub(super) fn poll(
        &mut self,
        source: &Source,
        read: impl FnOnce(&Request) -> io::Result<Response> + Send + 'static,
    ) {
        if let Some(receiver) = &self.in_flight {
            match receiver.try_recv() {
                Ok((source, requested_at, Some(page))) => {
                    self.observations.accept(source, &page, requested_at);
                }
                Ok((_, _, None)) | Err(mpsc::TryRecvError::Disconnected) => {}
                Err(mpsc::TryRecvError::Empty) => return,
            }
            self.in_flight = None;
        }
        let now = Instant::now();
        if self.last_poll.as_ref().is_some_and(|(previous, at)| {
            previous == source && now.duration_since(*at) < POLL_INTERVAL
        }) {
            return;
        }
        let request = attention::request(source.as_deref(), self.observations.cursor(source));
        let (sender, receiver) = mpsc::channel();
        self.in_flight = Some(receiver);
        self.last_poll = Some((source.clone(), now));
        let source = source.clone();
        std::thread::spawn(move || {
            let reply = attention::decode(read(&request));
            let _ = sender.send((source, now, reply));
        });
    }

    pub(super) fn label(&self, target: &Selection) -> Option<&'static str> {
        self.observations
            .reasons(&target.peer, &target.name, &target.instance, Instant::now())
            .next()
            .map(attention::label)
    }
}
