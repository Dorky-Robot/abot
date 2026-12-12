//! A task that has ended closes the session it ran in (Felix, 10-28: "we
//! should cleanup if we determine or the session itself determines its done
//! and have done /abot-land"). Never on a timer: land, dead-end and park are
//! the only triggers, and only once they have succeeded.
//!
//! A `claude --bg` job knows its short id (`crate::session`), so abot
//! stops it itself, once the turn it landed in has ended. Land runs inside
//! a tool call, so the session is always mid-turn when abot returns; until
//! 2.10 a detached `claude stop` fired a fixed 30 seconds later, whatever the
//! session was doing then, and a session that kept working after landing was
//! cut off in its next tool call (proved on the Studio, 12-11: landed, then a
//! 100-second step, stopped 30 seconds in). Now abot starts itself again,
//! detached (`abot close-after-turn`), and that process watches the job's own
//! `state.json`: while the turn runs (`tempo` "active") or the session waits
//! for an answer (`blocked`), it waits; once the turn is over (`tempo`
//! "idle"), it gives the last message `ABOT_CLOSE_DELAY` seconds (10) to get
//! out, looks once more, and runs `claude stop <short>`. If the job is
//! stopped by anything else first, it does nothing. It is the session ending
//! itself, started by its own land, never a sweep of other sessions.
//!
//! Stopping a live Remote Control session archives its sidebar entry, and
//! `claude attach <short>` brings it back. A session started in the desktop
//! app or on claude.ai has no job id and no CLI that archives it, so abot
//! says so and names its id.
//!
//! Everything here goes to stderr: land's last stdout line stays runnable.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub fn after_end(keep_open: bool) {
    let in_claude = std::env::var_os("CLAUDECODE").is_some();
    let in_job = std::env::var("CLAUDE_JOB_DIR").is_ok_and(|s| !s.trim().is_empty());
    if !in_claude && !in_job {
        return; // a person at a terminal: nothing to close
    }
    if keep_open {
        eprintln!("this session stays open (--keep-open)");
        return;
    }
    let me = crate::session::me();
    let Some(short) = me.job else {
        match me.session {
            Some(sid) => eprintln!(
                "ARCHIVE-SELF: {sid}: this session is not a claude --bg job, so abot can't close it. \
                 If you have an archive_session tool, call it on that id as your very last action; \
                 otherwise end your last message with one line asking Felix to archive this session."
            ),
            None => eprintln!(
                "ARCHIVE-SELF: (this session's id is unknown to abot): it is not a claude --bg job, so abot can't close it. \
                 If you have get_session and archive_session tools, call get_session with no id to learn yours, \
                 then archive_session on it as your very last action; \
                 otherwise end your last message with one line asking Felix to archive this session."
            ),
        }
        return;
    };
    let state = crate::session::state_path(&short);
    let spawned = std::env::current_exe().and_then(|exe| {
        let mut c = Command::new(exe);
        c.arg("close-after-turn").arg(&short);
        if let Some(p) = &state {
            c.arg(p);
        }
        // Its own process group and HUP ignored, so it outlives the tool
        // call, the shell and the turn it was started from.
        c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        {
            use std::os::unix::process::CommandExt;
            c.process_group(0);
            unsafe {
                c.pre_exec(|| {
                    libc::signal(libc::SIGHUP, libc::SIG_IGN);
                    Ok(())
                });
            }
        }
        c.spawn()
    });
    match spawned {
        Ok(_) => eprintln!(
            "closing this session once this turn ends: claude stop {short} (claude attach {short} brings it back; \
             say your last words in this turn, and next time pass --keep-open to stay)"
        ),
        Err(e) => eprintln!("could not close this session ({e}); run: claude stop {short}"),
    }
}

/// What the job's state.json says about its turn.
#[derive(Debug, PartialEq)]
enum Turn {
    /// working, or waiting for an answer: not yet
    Running,
    /// the turn is over and nothing waits
    Over,
    /// stopped by something else: nothing left to do
    Stopped,
    /// no state.json to read
    Unknown,
}

fn turn(state: &Path) -> Turn {
    let Ok(text) = std::fs::read_to_string(state) else {
        return Turn::Unknown;
    };
    // Claude Code rewrites the file often; a read caught mid-write is "not yet".
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else {
        return Turn::Running;
    };
    let get = |k: &str| v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string();
    let (st, tempo) = (get("state"), get("tempo"));
    if st.is_empty() && tempo.is_empty() {
        return Turn::Unknown; // a Claude Code that doesn't say: nothing to watch
    }
    if st == "stopped" {
        Turn::Stopped
    } else if tempo == "idle" && st != "working" && st != "blocked" {
        Turn::Over
    } else {
        Turn::Running
    }
}

fn secs(k: &str, default: f64) -> Duration {
    Duration::from_secs_f64(std::env::var(k).ok().and_then(|d| d.parse::<f64>().ok()).filter(|d| *d >= 0.0).unwrap_or(default))
}

fn note(state: Option<&Path>, line: &str) {
    let Some(dir) = state.and_then(Path::parent).filter(|d| d.is_dir()) else { return };
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("abot-close.log")) {
        let _ = writeln!(f, "{} {line}", now());
    }
}

fn now() -> String {
    chrono::Utc::now().format("%FT%TZ").to_string()
}

/// The detached half: wait for the turn that landed to end, then stop the job.
pub fn close_after_turn(short: &str, state: Option<PathBuf>) {
    let poll = secs("ABOT_CLOSE_POLL", 2.0);
    let grace = secs("ABOT_CLOSE_DELAY", 10.0);
    // A daemon that died leaves state.json saying "working" for ever; a
    // waiter that outlives a day is waiting on nothing.
    let give_up = Instant::now() + secs("ABOT_CLOSE_GIVE_UP", 86_400.0);
    let st = state.as_deref();
    note(st, &format!("waiting for the turn to end, then claude stop {short}"));
    loop {
        match st.map(turn).unwrap_or(Turn::Unknown) {
            Turn::Stopped => {
                note(st, "stopped by something else first; nothing to do");
                return;
            }
            Turn::Unknown => {
                // No state.json to watch: a plain stop after the grace.
                std::thread::sleep(grace);
                break;
            }
            Turn::Over => {
                std::thread::sleep(grace);
                // Felix may have spoken in those seconds: then it's a new turn.
                match st.map(turn).unwrap_or(Turn::Unknown) {
                    Turn::Over | Turn::Unknown => break,
                    Turn::Stopped => return,
                    Turn::Running => {}
                }
            }
            Turn::Running => {}
        }
        if Instant::now() > give_up {
            note(st, "the turn never ended in a day; giving up, nothing stopped");
            return;
        }
        std::thread::sleep(poll);
    }
    let claude = std::env::var("ABOT_CLAUDE").ok().filter(|m| !m.trim().is_empty()).unwrap_or_else(|| "claude".into());
    let ok = Command::new(&claude).args(["stop", short]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
    note(st, &format!("turn over; claude stop {short}: {}", match ok {
        Ok(s) if s.success() => "ok".to_string(),
        Ok(s) => format!("exit {s}"),
        Err(e) => e.to_string(),
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with(json: &str) -> Turn {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("state.json");
        std::fs::write(&p, json).unwrap();
        turn(&p)
    }

    #[test]
    fn reads_the_turn_from_state_json() {
        assert_eq!(with(r#"{"state":"working","tempo":"active"}"#), Turn::Running);
        assert_eq!(with(r#"{"state":"working","tempo":"blocked"}"#), Turn::Running);
        assert_eq!(with(r#"{"state":"blocked","tempo":"blocked"}"#), Turn::Running, "waiting on an answer is not over");
        assert_eq!(with(r#"{"state":"done","tempo":"idle"}"#), Turn::Over);
        assert_eq!(with(r#"{"state":"stopped","tempo":"idle"}"#), Turn::Stopped);
        assert_eq!(with("{\"state\":\"wor"), Turn::Running, "a read caught mid-write waits");
        assert_eq!(turn(Path::new("/nonexistent/state.json")), Turn::Unknown);
        assert_eq!(with(r#"{"daemonShort":"ab12cd34"}"#), Turn::Unknown, "nothing said about the turn");
    }
}
