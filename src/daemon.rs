//! The background service: event loop, clock and control interface.

use crate::{
    bus::{self, BacklightClient, LogindClient, Notice, ProxyClient},
    config::Config,
    controller::{Controller, Event},
    status::Status,
};
use rustix::time::{ClockId, clock_gettime};
use std::{
    env, fs,
    future::{pending, poll_fn},
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, mpsc},
    task::{Poll, Waker},
    thread,
    time::Duration,
};
use zbus::{Connection, block_on, connection::Builder, fdo, interface};

pub const BUS_NAME: &str = "io.github.phuocdon25.AutoKeyLight";
pub const OBJECT_PATH: &str = "/io/github/phuocdon25/AutoKeyLight";

enum Request {
    Status,
    Pause,
    Resume,
}

struct Command {
    request: Request,
    answer: Answer,
}

type Outcome = Result<Status, String>;

/// Carries one result from the main loop to a waiting control call.
#[derive(Clone, Default)]
struct Answer(Arc<Mutex<(Option<Outcome>, Option<Waker>)>>);

impl Answer {
    fn give(&self, outcome: Outcome) {
        let mut slot = self.0.lock().expect("no panic while locked");
        slot.0 = Some(outcome);
        if let Some(waker) = slot.1.take() {
            waker.wake();
        }
    }

    async fn wait(self) -> Outcome {
        poll_fn(|cx| {
            let mut slot = self.0.lock().expect("no panic while locked");
            match slot.0.take() {
                Some(outcome) => Poll::Ready(outcome),
                None => {
                    slot.1 = Some(cx.waker().clone());
                    Poll::Pending
                }
            }
        })
        .await
    }
}

struct Control(mpsc::Sender<Notice<Command>>);

impl Control {
    /// Must not block: a call can arrive before [`serve`] has finished, and
    /// the main loop only starts after that.
    async fn send(&self, request: Request) -> fdo::Result<Status> {
        let answer = Answer::default();
        let command = Command {
            request,
            answer: answer.clone(),
        };
        self.0
            .send(Notice::Command(command))
            .map_err(|_| fdo::Error::Failed("the service is stopping".into()))?;
        answer.wait().await.map_err(fdo::Error::Failed)
    }
}

#[interface(name = "io.github.phuocdon25.AutoKeyLight1")]
impl Control {
    /// The current status as JSON.
    async fn status(&self) -> fdo::Result<String> {
        let status = self.send(Request::Status).await?;
        serde_json::to_string(&status).map_err(|error| fdo::Error::Failed(error.to_string()))
    }

    async fn pause(&self) -> fdo::Result<()> {
        self.send(Request::Pause).await.map(drop)
    }

    async fn resume(&self) -> fdo::Result<()> {
        self.send(Request::Resume).await.map(drop)
    }
}

/// Owning the bus name makes this the only controller of the user's session.
fn serve(notices: mpsc::Sender<Notice<Command>>) -> Result<(), String> {
    let (ready, started) = mpsc::channel();
    let run = move || {
        block_on(async {
            let result = Builder::session()
                .serve_at(OBJECT_PATH, Control(notices))
                .name(BUS_NAME)
                // By default a second instance would take the name over while
                // the first one keeps running.
                .allow_name_replacements(false)
                .replace_existing_names(false)
                .build()
                .await;
            let connection: Result<Connection, String> = result.map_err(|error| match error {
                zbus::Error::NameTaken => "another AutoKeyLight is already running".into(),
                error => format!("cannot offer the control interface: {error}"),
            });
            match connection {
                Ok(_connection) => {
                    let _ = ready.send(Ok(()));
                    pending::<()>().await;
                }
                Err(error) => {
                    let _ = ready.send(Err(error));
                }
            }
        });
    };
    thread::Builder::new()
        .name("control".into())
        .spawn(run)
        .map_err(|error| format!("cannot start a thread: {error}"))?;
    started
        .recv()
        .map_err(|_| "the control interface stopped".to_owned())?
}

/// Remembers a pause across a service restart. Systemd removes the directory
/// when the service is stopped, which includes every logout.
struct PauseFile(Option<PathBuf>);

impl PauseFile {
    fn new() -> Self {
        let dir = env::var_os("RUNTIME_DIRECTORY")
            .map(PathBuf::from)
            .or_else(|| {
                env::var_os("XDG_RUNTIME_DIR").map(|dir| PathBuf::from(dir).join("autokeylight"))
            });
        Self(dir.map(|dir| dir.join("paused")))
    }

    fn exists(&self) -> bool {
        self.0.as_ref().is_some_and(|path| path.exists())
    }

    fn set(&self, paused: bool) -> Result<(), String> {
        let Some(path) = &self.0 else { return Ok(()) };
        let result = if paused {
            path.parent()
                .map_or(Ok(()), fs::create_dir_all)
                .and_then(|()| fs::write(path, ""))
        } else {
            match fs::remove_file(path) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
                other => other,
            }
        };
        result.map_err(|error| format!("cannot update {}: {error}", path.display()))
    }
}

/// The first value stands still during suspend, the second does not.
fn clocks() -> (Duration, Duration) {
    let read = |id| {
        let time = clock_gettime(id);
        Duration::new(time.tv_sec as u64, time.tv_nsec as u32)
    };
    (read(ClockId::Monotonic), read(ClockId::Boottime))
}

/// Runs until a bus is lost. `sysfs` is `/sys` outside of tests.
pub fn run(config: Config, sysfs: &Path) -> Result<(), String> {
    let (sender, notices) = mpsc::channel();
    serve(sender.clone())?;
    let (system, session) = bus::connect(&sender)?;
    let pause_file = PauseFile::new();
    let mut controller = Controller::new(
        config,
        sysfs,
        ProxyClient(system.clone()),
        BacklightClient {
            system: system.clone(),
            session: session.clone(),
        },
        LogindClient { system, session },
        pause_file.exists(),
    );

    let (mut now, boot) = clocks();
    let mut suspended = boot.saturating_sub(now);
    let mut next = None;
    loop {
        // Everything already announced is considered before acting.
        while let Some(notice) = next.take().or_else(|| notices.try_recv().ok()) {
            match notice {
                Notice::Hardware(event) => controller.handle(event, now),
                Notice::BusLost(bus) => return Err(format!("lost the {bus} bus")),
                Notice::Command(command) => {
                    let result = match command.request {
                        Request::Status => Ok(()),
                        Request::Pause => {
                            controller.pause(now);
                            pause_file.set(true)
                        }
                        Request::Resume => {
                            controller.resume(now);
                            pause_file.set(false)
                        }
                    };
                    command.answer.give(result.map(|()| controller.status(now)));
                }
            }
        }
        controller.tick(now);

        let wait = controller
            .next_wake(now)
            .saturating_sub(clocks().0)
            .max(Duration::from_millis(1));
        next = notices.recv_timeout(wait).ok();

        let boot;
        (now, boot) = clocks();
        let total = boot.saturating_sub(now);
        if total > suspended + Duration::from_secs(1) {
            // The machine slept. logind normally says so, but a decision from
            // before must not survive even if its message is late or missing.
            controller.handle(Event::Sleep(false), now);
        }
        suspended = total;
    }
}
