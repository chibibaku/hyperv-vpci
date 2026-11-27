use std::{
    collections::VecDeque,
    fmt,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const MAX_ACCESS: usize = 2048;
const MAX_MESSAGES: usize = 256;

#[derive(Debug)]
pub enum Event {
    Diagnostic(String),
    Access(String),
    GuestMessage(Vec<u8>),
    DroppedAccess(usize),
}

impl fmt::Display for Event {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Diagnostic(message) | Self::Access(message) => f.write_str(message),
            Self::GuestMessage(bytes) => write!(f, "Guest: {:?}", String::from_utf8_lossy(bytes)),
            Self::DroppedAccess(count) => {
                write!(f, "Skipped {count} access events (log queue full)")
            }
        }
    }
}

pub struct LogEntry {
    pub elapsed: Duration,
    pub event: Event,
}

impl fmt::Display for LogEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{:>9.3}s] {}", self.elapsed.as_secs_f64(), self.event)
    }
}

struct Queue {
    start: Instant,
    events: VecDeque<LogEntry>,
    access_count: usize,
    dropped_access: usize,
}

impl Queue {
    fn push(&mut self, event: Event) {
        self.events.push_back(LogEntry {
            elapsed: self.start.elapsed(),
            event,
        });
    }

    fn push_message(&mut self, event: Event) -> bool {
        if self.events.len() - self.access_count >= MAX_MESSAGES {
            return false;
        }
        self.push(event);
        true
    }
}

#[derive(Clone)]
pub struct Publisher {
    capture_access: bool,
    queue: Arc<Mutex<Queue>>,
}

pub(crate) struct Events(Arc<Mutex<Queue>>);

pub(crate) fn channel(capture_access: bool) -> (Publisher, Events) {
    let queue = Arc::new(Mutex::new(Queue {
        start: Instant::now(),
        events: VecDeque::new(),
        access_count: 0,
        dropped_access: 0,
    }));
    (
        Publisher {
            capture_access,
            queue: queue.clone(),
        },
        Events(queue),
    )
}

impl Publisher {
    pub fn capture_access(&self) -> bool {
        self.capture_access
    }

    pub fn access(&self, args: fmt::Arguments<'_>) {
        if !self.capture_access {
            return;
        }
        let mut queue = self.queue.lock().unwrap_or_else(|error| error.into_inner());
        if queue.access_count == MAX_ACCESS {
            queue.dropped_access = queue.dropped_access.saturating_add(1);
        } else {
            queue.push(Event::Access(args.to_string()));
            queue.access_count += 1;
        }
    }

    pub fn diagnostic(&self, args: fmt::Arguments<'_>) {
        let mut queue = self.queue.lock().unwrap_or_else(|error| error.into_inner());
        queue.push_message(Event::Diagnostic(args.to_string()));
    }

    pub fn message(&self, bytes: &[u8]) -> bool {
        let mut queue = self.queue.lock().unwrap_or_else(|error| error.into_inner());
        queue.push_message(Event::GuestMessage(bytes.to_vec()))
    }
}

impl Events {
    pub fn next(&self) -> Option<LogEntry> {
        let mut queue = self.0.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(entry) = queue.events.pop_front() {
            if matches!(entry.event, Event::Access(_) | Event::DroppedAccess(_)) {
                queue.access_count -= 1;
            }
            // Put an overflow summary after the events that filled the queue.
            if queue.access_count < MAX_ACCESS / 2 && queue.dropped_access != 0 {
                let dropped = std::mem::take(&mut queue.dropped_access);
                queue.push(Event::DroppedAccess(dropped));
                queue.access_count += 1;
            }
            return Some(entry);
        }
        None
    }
}
