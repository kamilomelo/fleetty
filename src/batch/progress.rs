use super::Completion;
use crate::{
    auth::terminal_size,
    inventory::Host,
    kartouche::{self, Stream, Style},
    ui::{interactive, menu_marks},
};
use std::{
    collections::BTreeMap,
    fmt::Write as _,
    io::{self, Write},
    sync::{Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};

struct Stage {
    name: &'static str,
    started: Instant,
    detail: String,
}

#[derive(Default)]
struct Display {
    active: BTreeMap<usize, Stage>,
    finished: usize,
    failed: usize,
    lines: usize,
    previous: String,
    paused: bool,
    stopped: bool,
}

pub(super) struct Dashboard<'a> {
    hosts: &'a [&'a Host],
    display: Option<Mutex<Display>>,
}

impl<'a> Dashboard<'a> {
    pub fn new(hosts: &'a [&'a Host]) -> Self {
        let live =
            interactive() && terminal_size().is_some_and(|(rows, cols)| rows >= 6 && cols >= 48);
        Self {
            hosts,
            display: live.then(Mutex::default),
        }
    }

    // Only the renderer writes live updates. A slow terminal or a long AUR
    // review never creates a queue of package output.
    pub fn watch<T>(&self, run: impl FnOnce() -> T) -> T {
        let Some(display) = &self.display else {
            return run();
        };
        thread::scope(|scope| {
            let (stop, tick) = mpsc::channel::<()>();
            scope.spawn(move || {
                while let Err(mpsc::RecvTimeoutError::Timeout) =
                    tick.recv_timeout(Duration::from_millis(250))
                {
                    let mut view = display.lock().unwrap();
                    if !view.paused {
                        view.draw(self.hosts);
                    }
                }
            });
            let result = run();
            drop(stop);
            result
        })
    }

    pub fn host(&self, index: usize) -> Progress<'_> {
        Progress {
            dashboard: self,
            index,
        }
    }

    pub fn stop(&self) {
        self.pause(true);
    }

    fn pause(&self, stopped: bool) {
        if let Some(display) = &self.display {
            let mut view = display.lock().unwrap();
            view.stopped = stopped;
            view.draw(self.hosts);
            view.lines = 0;
            view.previous.clear();
            view.paused = true;
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Progress<'a> {
    dashboard: &'a Dashboard<'a>,
    index: usize,
}

impl Progress<'_> {
    pub fn live(self) -> bool {
        self.dashboard.display.is_some()
    }

    pub fn stage(self, name: &'static str) {
        if let Some(display) = &self.dashboard.display {
            display.lock().unwrap().active.insert(
                self.index,
                Stage {
                    name,
                    started: Instant::now(),
                    detail: String::new(),
                },
            );
        } else {
            println!(
                "{} {}  {name}",
                menu_marks().0,
                self.dashboard.hosts[self.index].target()
            );
        }
    }

    pub fn package_line(self, line: &[u8]) {
        if let Some(display) = &self.dashboard.display {
            let detail = clean_line(line);
            if !detail.is_empty()
                && let Some(stage) = display.lock().unwrap().active.get_mut(&self.index)
            {
                stage.detail = detail;
            }
        }
    }

    pub fn foreground<T>(self, review: impl FnOnce() -> T) -> T {
        self.dashboard.pause(false);
        let result = review();
        if let Some(display) = &self.dashboard.display {
            display.lock().unwrap().paused = false;
        }
        result
    }

    pub fn complete(self, result: &Completion) {
        if let Some(display) = &self.dashboard.display {
            let mut view = display.lock().unwrap();
            view.active.remove(&self.index);
            view.finished += 1;
            view.failed += usize::from(result.is_err());
        }
    }
}

fn clean_line(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let mut chars = text.trim().chars();
    let mut out = String::new();
    while let Some(c) = chars.next() {
        match c {
            '\x1b' => match chars.next() {
                Some('[') => {
                    chars.find(|c| ('@'..='~').contains(c));
                }
                Some(']') => break,
                _ => {}
            },
            c if c.is_control()
                || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}') => {}
            _ => out.push(c),
        }
        if out.len() >= 512 {
            break;
        }
    }
    out
}

fn clipped(text: &str, width: usize) -> &str {
    let mut remaining = width;
    for (i, c) in text.char_indices() {
        // Reserve two cells for potentially wide package output.
        let Some(left) = remaining.checked_sub(if c.is_ascii() { 1 } else { 2 }) else {
            return &text[..i];
        };
        remaining = left;
    }
    text
}

impl Display {
    fn draw(&mut self, hosts: &[&Host]) {
        let Some((rows, cols)) = terminal_size() else {
            return;
        };
        if rows < 6 || cols < 48 {
            return;
        }
        let frame = self.frame(hosts, rows as usize, cols as usize - 1);
        if self.previous == frame {
            return;
        }
        let mut output = String::new();
        if self.lines > 0 {
            write!(output, "\x1b[{}A\r\x1b[J", self.lines).unwrap();
        }
        self.lines = frame.lines().count();
        output.push_str(&frame);
        self.previous = frame;
        let _ = io::stdout().lock().write_all(output.as_bytes());
    }

    fn frame(&self, hosts: &[&Host], rows: usize, width: usize) -> String {
        let total = hosts.len();
        let running = self.active.len();
        let queued = total - self.finished - running;
        let line = menu_marks().0;
        let remaining = if self.stopped && queued > 0 {
            "skipped"
        } else {
            "queued"
        };
        let summary = format!(
            "{} ok, {} flagged, {running} active, {queued} {remaining}",
            self.finished - self.failed,
            self.failed
        );
        let bar = kartouche::render_frame(
            Style::Line,
            self.finished,
            total,
            clipped(&summary, width - 4),
            &[],
            Stream::Stdout,
        );
        let (bar, tail) = bar.split_once('\n').unwrap();
        let mut frame = format!("{bar}  {}%\n", self.finished * 100 / total);
        let mut available = rows - 3;
        for (i, (&index, stage)) in self.active.iter().enumerate() {
            if available == 1 && i + 1 < running {
                writeln!(frame, "{line} + {} more active", running - i).unwrap();
                break;
            }
            let host = hosts[index];
            let mut target = host.target();
            let address = host.dial_address();
            if address != host.address {
                write!(target, " via {address}").unwrap();
            }
            let seconds = stage.started.elapsed().as_secs();
            let timer = format!("{}m {:02}s", seconds / 60, seconds % 60);
            let label = format!("{target}  {}", stage.name);
            writeln!(
                frame,
                "{line} {}  {timer}",
                clipped(&label, width.saturating_sub(timer.len() + 5))
            )
            .unwrap();
            available -= 1;
            if !stage.detail.is_empty() && available > running - i - 1 {
                writeln!(frame, "{line}   {}", clipped(&stage.detail, width - 5)).unwrap();
                available -= 1;
            }
        }
        writeln!(frame, "{tail}").unwrap();
        frame
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{batch::Issue, results::ResultKind};

    #[test]
    fn live_progress_counts_flagged_hosts_and_clears_old_package_lines() {
        let host = Host::for_test("admin");
        let hosts = [&host; 4];
        let dashboard = Dashboard {
            hosts: &hosts,
            display: Some(Mutex::default()),
        };
        let frame = || {
            dashboard
                .display
                .as_ref()
                .unwrap()
                .lock()
                .unwrap()
                .frame(&hosts, 20, 79)
        };
        assert!(frame().contains("0/4  0%"));
        dashboard.host(0).complete(&Ok(ResultKind::Unchanged));
        dashboard
            .host(1)
            .complete(&Err(Issue::Uncertain("disconnected".into())));
        let active = dashboard.host(2);
        active.stage("Updating official packages");
        active.package_line(b"\x1b[32m(42/98) upgrading linux\x1b[0m\x1b]52;hidden\x07");
        let text = frame();
        assert!(text.contains("2/4  50%"));
        assert!(text.contains("1 ok, 1 flagged, 1 active, 1 queued"));
        assert!(text.contains("(42/98) upgrading linux\n"));
        assert!(!text.contains("hidden"));
        active.stage("Verifying reboot");
        assert!(!frame().contains("upgrading linux"));
        active.complete(&Ok(ResultKind::Done));
        dashboard.host(3).complete(&Ok(ResultKind::RebootPending));
        assert!(frame().contains("4/4  100%"));
    }

    #[test]
    fn crowded_display_reserves_space_for_the_summary() {
        let host = Host::for_test("admin");
        let hosts = [&host; 8];
        let dashboard = Dashboard {
            hosts: &hosts,
            display: Some(Mutex::default()),
        };
        for index in 0..hosts.len() {
            dashboard.host(index).stage("Updating official packages");
            dashboard.host(index).package_line(&[b'x'; 4096]);
        }
        let text = dashboard
            .display
            .unwrap()
            .into_inner()
            .unwrap()
            .frame(&hosts, 6, 47);
        assert_eq!(text.lines().count(), 5);
        assert!(text.contains("+ 6 more active"));
        assert!(text.contains("8 active, 0 queued"));
        assert_eq!(clipped("abc界d", 4), "abc");
    }
}
