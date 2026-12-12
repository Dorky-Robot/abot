//! decide: one of Felix's decisions is a said entry in the rules graph under
//! the next `d-<n>`, landed on origin's main at once, wherever it is run.
//! The graph is the one place decisions live; everything that shows them
//! reads it (graph/index.json, or the entries).

use crate::ctx::Ctx;
use crate::rules::{graph, source::Source};
use anyhow::{Result, bail};

/// How many times a decision tries for an id before giving up: each try
/// reads origin's main again, so only a run of others' decisions landing
/// in the same second uses them up.
const TRIES: usize = 4;

pub fn decide(ctx: &Ctx, text: &str, why: &str, about: &[String], by: &str, json_out: bool, subject: Option<&str>, rule: Option<&str>) -> Result<()> {
    if text.trim().is_empty() || why.trim().is_empty() {
        bail!("a decision needs its text and --why");
    }
    let about: Vec<String> = about.iter().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
    if about.is_empty() {
        bail!("--about needs at least one project, e.g. --about org,overview");
    }
    let g = ctx.require_log()?;
    if !g.has_origin() {
        bail!("the log at {} has no origin, so a decision can't land where everyone reads it", ctx.log.display());
    }
    let mut last = String::new();
    for _ in 0..TRIES {
        if let Some(why) = ctx.read_from_origin()? {
            bail!("origin can't be reached, so nothing was decided ({why})");
        }
        let id = format!("d-{}", next_number(&graph::load(&Source::Rev(ctx.log_git(), ctx.base()), None)?));
        let args = super::rules::EntryArgs {
            said: Some(text.trim().to_string()),
            about: subject.map(String::from),
            rule: rule.map(String::from),
            by: Some(by.to_string()),
            why: Some(why.trim().to_string()),
            where_: Some(where_for(&about)),
            id: Some(id.clone()),
            message: Some(subject_line(&id, text)),
            trailer: Some(trailers(&id, by, &about)),
            on_main: true,
            accept: true,
            json: json_out,
            ..Default::default()
        };
        match super::rules::entry_add(ctx, args) {
            Ok(_) => {
                if !json_out {
                    println!("decided {id}: it is in the rules graph on origin's main");
                }
                return Ok(());
            }
            // Someone else's decision took this id between the read and the
            // push: read main again and take the next one.
            Err(e) if format!("{e:#}").contains("is already in the graph") => last = format!("{e:#}"),
            Err(e) => return Err(e),
        }
    }
    bail!("no free decision id after {TRIES} tries: {last}")
}

/// One more than the highest `d-<n>` in the graph.
pub fn next_number(g: &graph::Graph) -> u64 {
    g.entries.iter().filter_map(|e| e.id.strip_prefix("d-")?.parse::<u64>().ok()).max().unwrap_or(0) + 1
}

/// The entry's `where:`, which is also how a reader knows the projects a
/// decision is about (an entry's own `about` is its one subject).
pub fn where_for(about: &[String]) -> String {
    format!("abot decide (about {})", about.join(", "))
}

fn subject_line(id: &str, text: &str) -> String {
    format!("{id}: {}", first_sentence(text, 150))
}

/// `abot orient <project>` finds a project's decisions by these.
fn trailers(id: &str, by: &str, about: &[String]) -> String {
    format!("Decision: {id}\nDecided-by: {by}\nAbout: {}", about.join(", "))
}

pub fn first_sentence(text: &str, limit: usize) -> String {
    let s: Vec<char> = text.split_whitespace().collect::<Vec<_>>().join(" ").chars().collect();
    // A sentence ends at ". " or "; ", but never inside a quotation: decisions
    // open with Felix's words verbatim, and his quotes have periods in them.
    let mut end = s.len();
    let mut quoted = false;
    for (i, ch) in s.iter().enumerate() {
        match ch {
            '"' => quoted = !quoted,
            '“' => quoted = true,
            '”' => quoted = false,
            '.' | ';' if !quoted && (i + 1 == s.len() || s[i + 1] == ' ') => {
                end = i;
                break;
            }
            _ => {}
        }
    }
    let s = &s[..end];
    if s.len() <= limit {
        s.iter().collect()
    } else {
        // Cut at a word boundary so a long quote never ends mid-word.
        let head = &s[..limit - 1];
        let at = head.iter().rposition(|c| *c == ' ').filter(|&p| p > limit / 2).unwrap_or(limit - 1);
        let cut: String = head[..at].iter().collect();
        format!("{}…", cut.trim_end())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_sentence_like_python() {
        assert_eq!(first_sentence("Felix, 10-14: \"go\". More.", 150), "Felix, 10-14: \"go\"");
        assert_eq!(first_sentence("v1.2 is out; then", 150), "v1.2 is out");
        assert_eq!(first_sentence("a   b\n c", 150), "a b c");
        let long = "x".repeat(200);
        let f = first_sentence(&long, 150);
        assert_eq!(f.chars().count(), 150);
        assert!(f.ends_with('…'));
    }

    #[test]
    fn first_sentence_runs_to_the_end_of_a_quote() {
        // d-132 was cut to `Felix, 10-15: "yes` by the period inside the quote.
        assert_eq!(
            first_sentence("Felix, 10-15: \"yes. lets do it. ship it\". Then more.", 150),
            "Felix, 10-15: \"yes. lets do it. ship it\""
        );
        assert_eq!(first_sentence("Felix: “ok. go” then. Rest.", 150), "Felix: “ok. go” then");
        let long = format!("Felix: \"{}\"", "word ".repeat(60));
        let f = first_sentence(&long, 150);
        assert!(f.ends_with("word…"), "{f}");
        assert!(f.chars().count() <= 150);
    }

    #[test]
    fn where_names_the_projects() {
        // Readers take a decision's projects from here, as from the
        // imported ones' `(felix-decisions.json, about a, b)`.
        assert_eq!(where_for(&["org".into(), "overview".into()]), "abot decide (about org, overview)");
    }

    #[test]
    fn trailers_carry_id_and_projects() {
        assert_eq!(trailers("d-2", "Felix", &["org".into()]), "Decision: d-2\nDecided-by: Felix\nAbout: org");
        assert_eq!(subject_line("d-2", "Ship it. Now."), "d-2: Ship it");
    }
}
