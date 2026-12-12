//! The rules graph (docs/rules-graph.md in the log). Felix's rules are an
//! append-only log of entries under graph/entries/; code folds them into one
//! root per subject; a model writes facts and clashes from their parents
//! only, each answer kept under a fingerprint of its inputs; code compiles
//! the graph word for word into knowledge/<project>/, the files layouts
//! name, and graph/index.json. Nothing here runs on a clock: the session
//! that adds an entry builds, and `abot land` checks.

pub mod compile;
pub mod entry;
pub mod graph;
pub mod source;

use crate::git::Git;
use anyhow::Result;
use graph::{Graph, Model};
use source::Source;
use std::collections::BTreeSet;

pub struct Built {
    pub graph: Graph,
    pub report: graph::Report,
    /// Compiled files whose text changed (written), and ones removed.
    pub rewrote: Vec<String>,
    pub removed: Vec<String>,
    pub state_files: Vec<String>,
}

/// Build in a directory: work out stale facts (asking the model when one is
/// given), write what changed, compile, and list open clashes under each
/// project's Waits on Felix.
pub fn build(dir: &std::path::Path, model: Option<&mut dyn Model>, today: &str, where_: &str) -> Result<Built> {
    let src = Source::Dir(dir.to_path_buf());
    let mut g = graph::load(&src, None)?;
    let report = graph::resolve(&mut g, model, today, where_)?;
    for (p, text) in &report.writes {
        src.write(p, text)?;
    }
    if !report.stale.is_empty() {
        anyhow::bail!(
            "{} fact(s) have no stored answer for their inputs and no model was allowed: {}",
            report.stale.len(),
            report.stale.join(", ")
        );
    }
    let layouts = compile::load_layouts(&src)?;
    let out = compile::compile(&g, &src, &layouts, &state_projects(&src))?;
    let mut rewrote = vec![];
    for (p, text) in &out.files {
        if src.read(p).as_deref() != Some(text.as_str()) {
            src.write(p, text)?;
            rewrote.push(p.clone());
        }
    }
    // Compiled files nothing produces any more (a fact that is gone).
    let mut removed = vec![];
    for p in src.list("knowledge") {
        if out.files.contains_key(&p) {
            continue;
        }
        if src.read(&p).map(|t| t.starts_with(compile::STAMP)).unwrap_or(false) {
            src.remove(&p)?;
            removed.push(p);
        }
    }
    let state_files = waits_on_felix(&src, &g)?;
    Ok(Built { graph: g, report, rewrote, removed, state_files })
}

/// The projects that have a state file: each gets a knowledge/ folder.
pub fn state_projects(src: &Source) -> Vec<String> {
    src.list("state/projects")
        .iter()
        .filter_map(|p| p.strip_prefix("state/projects/")?.strip_suffix(".md").map(String::from))
        .filter(|p| !p.contains('/'))
        .collect()
}

/// Put each project's open clashes under its Waits on Felix, replacing the
/// lines an earlier build wrote there (they start `- Rules graph clash/`).
fn waits_on_felix(src: &Source, g: &Graph) -> Result<Vec<String>> {
    let mut projects: BTreeSet<String> = g.clashes.values().map(|c| c.project.clone()).collect();
    // Projects that had a line before and have none now.
    for p in src.list("state/projects") {
        if let Some(text) = src.read(&p) {
            if text.contains("- Rules graph clash/") {
                if let Some(slug) = p.strip_prefix("state/projects/").and_then(|s| s.strip_suffix(".md")) {
                    projects.insert(slug.to_string());
                }
            }
        }
    }
    let mut changed = vec![];
    for p in projects {
        let path = format!("state/projects/{p}.md");
        let Some(text) = src.read(&path) else { continue };
        let lines: Vec<String> = g
            .clashes
            .values()
            .filter(|c| c.project == p && c.status == "open")
            .map(compile::clash_line)
            .collect();
        let new = with_waits(&text, &lines);
        if new != text {
            src.write(&path, &new)?;
            changed.push(path);
        }
    }
    Ok(changed)
}

pub fn with_waits(text: &str, lines: &[String]) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut in_waits = false;
    let mut placed = false;
    for line in text.lines() {
        if line.starts_with("## ") {
            if in_waits && !placed {
                out.extend(lines.iter().cloned());
                placed = true;
            }
            in_waits = line.trim() == "## Waits on Felix";
            out.push(line.to_string());
            if in_waits {
                out.extend(lines.iter().cloned());
                placed = true;
            }
            continue;
        }
        if line.starts_with("- Rules graph clash/") {
            continue;
        }
        out.push(line.to_string());
    }
    let mut s = out.join("\n");
    if text.ends_with('\n') {
        s.push('\n');
    }
    s
}

/// Everything `abot land` and `abot check` refuse, read from `src`.
pub fn check(src: &Source) -> Vec<String> {
    let mut p = Vec::new();
    if src.list("graph").is_empty() {
        return p;
    }
    let mut g = match graph::load(src, None) {
        Ok(g) => g,
        Err(e) => return vec![format!("rules graph: {e:#}")],
    };
    match graph::resolve(&mut g, None, "", "") {
        Ok(r) => {
            for id in r.stale {
                p.push(format!(
                    "rules graph: fact {id} has no stored answer for its inputs now (fingerprint {}); run `abot rules build`",
                    g.facts[&id].fingerprint
                ));
            }
        }
        Err(e) => p.push(format!("rules graph: {e:#}")),
    }
    for c in g.clashes.values() {
        for side in [&c.a, &c.b, &c.raised_by] {
            if g.kind(side).is_none() {
                p.push(format!("rules graph: {} names {side}, which is not a node", c.id));
            }
        }
    }
    for e in &g.entries {
        if let Some(c) = &e.settles {
            if !g.clashes.contains_key(c) {
                p.push(format!("rules graph: entry {} settles {c}, which is not a clash", e.id));
            }
        }
        if let Some(c) = &e.corrects {
            if g.kind(c).is_none() {
                p.push(format!("rules graph: entry {} corrects {c}, which is not a node", e.id));
            }
        }
    }
    let layouts = match compile::load_layouts(src) {
        Ok(l) => l,
        Err(e) => {
            p.push(format!("rules graph: {e:#}"));
            return p;
        }
    };
    let pages = compile::Pages::new(src, &layouts);
    for l in &layouts {
        p.extend(compile::prose_problems(l));
        p.extend(compile::include_quote_problems(&g, &pages, l));
    }
    if !p.is_empty() {
        return p;
    }
    let out = match compile::compile(&g, src, &layouts, &state_projects(src)) {
        Ok(o) => o,
        Err(e) => return vec![format!("rules graph: {e:#}")],
    };
    for (path, text) in &out.files {
        match src.read(path) {
            None => p.push(format!("{path}: missing; run `abot rules build`")),
            Some(t) if &t != text => p.push(match out.includes.get(path) {
                Some(inc) => format!(
                    "{path}: differs from a fresh compile (a hand edit, or a build not run after a change to {}); change the graph or that page, never this file, and run `abot rules build --no-model`",
                    inc.join(", ")
                ),
                None => format!(
                    "{path}: differs from a fresh compile of the graph (a hand edit, or a build not run); change the graph and run `abot rules build`"
                ),
            }),
            _ => {}
        }
    }
    for f in src.list("knowledge") {
        if !out.files.contains_key(&f) {
            p.push(format!("{f}: is not compiled from the graph; a file agents need is added by writing its layout (graph/layouts/{f})"));
        }
    }
    for c in g.clashes.values().filter(|c| c.status == "open") {
        let path = format!("state/projects/{}.md", c.project);
        let line = compile::clash_line(c);
        if let Some(text) = src.read(&path) {
            if !text.contains(&line) {
                p.push(format!("{path}: Waits on Felix doesn't list {}; run `abot rules build`", c.id));
            }
        }
    }
    p
}

/// An entry is written once: between `from` and `to`, files under
/// graph/entries/ may only be added.
pub fn entries_only_added(g: &Git, from: &str, to: &str) -> Vec<String> {
    let out = g
        .try_run(&["diff", "--name-status", "--no-renames", from, to, "--", "graph/entries"])
        .unwrap_or_default();
    out.lines()
        .filter(|l| !l.starts_with('A'))
        .map(|l| format!("{}: an entry is written once and never edited or removed; add a new entry that replaces it", l.split_whitespace().last().unwrap_or(l)))
        .collect()
}

/// Where a past change to a landed entry is excused by name. It settles a
/// mistake already on main, one line per change: `<entry path> <full commit
/// sha> <why>`. The normal way to change a rule is a new entry that replaces
/// the old one; this file never excuses that.
pub const AMENDED: &str = "graph/amended";

struct Amend {
    line: usize,
    path: String,
    sha: String,
}

/// The records in `graph/amended` at `rev`, and what is wrong with any line.
fn amended_at(g: &Git, rev: &str) -> (Vec<Amend>, Vec<String>) {
    let text = g.try_raw(&["show", &format!("{rev}:{AMENDED}")]).unwrap_or_default();
    let mut out: Vec<Amend> = vec![];
    let mut bad = vec![];
    for (i, l) in text.lines().enumerate() {
        let l = l.trim();
        if l.is_empty() || l.starts_with('#') {
            continue;
        }
        let mut w = l.splitn(3, char::is_whitespace);
        let (path, sha, why) = (w.next().unwrap_or(""), w.next().unwrap_or(""), w.next().unwrap_or("").trim());
        let full_sha = sha.len() == 40 && sha.chars().all(|c| c.is_ascii_hexdigit());
        if !path.starts_with("graph/entries/") || !path.ends_with(".md") || !full_sha || why.is_empty() {
            bad.push(format!(
                "{AMENDED}:{}: a line is `<entry path> <full commit sha> <why>`, one change each",
                i + 1
            ));
            continue;
        }
        if out.iter().any(|a| a.path == path && a.sha == sha) {
            bad.push(format!("{AMENDED}:{}: {path} {} is recorded twice", i + 1, &sha[..8]));
            continue;
        }
        out.push(Amend { line: i + 1, path: path.to_string(), sha: sha.to_string() });
    }
    (out, bad)
}

/// Whether commit `sha` changed `path` in its `rule:` line and nothing
/// else: the words, said or seen, by, about, the date, the proof and the
/// file itself stay as they landed. Err says what else it touched.
fn only_rule_changed(g: &Git, sha: &str, path: &str) -> std::result::Result<(), String> {
    let status = g
        .try_run(&["diff-tree", "--no-commit-id", "--name-status", "--no-renames", "-r", sha, "--", path])
        .unwrap_or_default();
    if status.trim() != format!("M\t{path}") {
        return Err("it did not only modify the file (it added, removed or renamed it)".into());
    }
    let (Some(before), Some(after)) = (
        g.try_raw(&["show", &format!("{sha}^:{path}")]),
        g.try_raw(&["show", &format!("{sha}:{path}")]),
    ) else {
        return Err("its file could not be read on both sides of it".into());
    };
    let (b, a): (Vec<&str>, Vec<&str>) = (before.lines().collect(), after.lines().collect());
    if b.len() != a.len() {
        return Err("it added or removed lines".into());
    }
    let changed: Vec<(&str, &str)> = b.iter().zip(&a).filter(|(x, y)| x != y).map(|(x, y)| (*x, *y)).collect();
    match changed.as_slice() {
        [(x, y)] if x.starts_with("rule:") && y.starts_with("rule:") => Ok(()),
        [] => Err("it changed no line".into()),
        _ => Err("it changed more than its rule: line".into()),
    }
}

/// The same over all of history up to `rev`: any commit that changed or
/// removed an entry, less a change `graph/amended` names that touched
/// only the entry's `rule:` line. A record that names no such change is
/// itself a problem, so the file can only ever excuse what it says.
pub fn entries_never_changed(g: &Git, rev: &str) -> Vec<String> {
    let out = g
        .try_run(&["log", "--format=commit %H", "--name-status", "--no-renames", "--diff-filter=MDRT", rev, "--", "graph/entries"])
        .unwrap_or_default();
    let (amended, mut v) = amended_at(g, rev);
    let mut used = vec![false; amended.len()];
    let mut sha = String::new();
    for l in out.lines() {
        if let Some(s) = l.strip_prefix("commit ") {
            sha = s.to_string();
            continue;
        }
        if l.trim().is_empty() {
            continue;
        }
        let path = l.split_whitespace().last().unwrap_or(l);
        let short = &sha[..sha.len().min(8)];
        if let Some(i) = amended.iter().position(|a| a.path == path && a.sha == sha) {
            used[i] = true;
            match only_rule_changed(g, &sha, path) {
                Ok(()) => continue,
                Err(why) => v.push(format!(
                    "{path}: changed after it landed, in {short}, and {AMENDED}:{} can't excuse it: {why}; Felix's words, said or seen, by, about, the date and the proof are never amended",
                    amended[i].line
                )),
            }
            continue;
        }
        v.push(format!("{path}: changed after it landed, in {short}; entries are written once"));
    }
    for (a, u) in amended.iter().zip(&used) {
        if !u {
            v.push(format!(
                "{AMENDED}:{}: {} {} names no change to that entry; remove the line",
                a.line,
                a.path,
                &a.sha[..8]
            ));
        }
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A throwaway log with one landed entry, made-up words throughout.
    fn log_with_entry() -> (tempfile::TempDir, Git) {
        let tmp = tempfile::tempdir().unwrap();
        let g = Git::new(tmp.path());
        g.run(&["init", "-q", "-b", "main"]).unwrap();
        g.run(&["config", "user.email", "t@example.invalid"]).unwrap();
        g.run(&["config", "user.name", "t"]).unwrap();
        g.run(&["config", "commit.gpgsign", "false"]).unwrap();
        write(tmp.path(), ENTRY, "said: 2026-01-02\nby: Someone\nabout: demo.thing\nrule: Paint the shed blue.\n\npaint the shed blue\n");
        commit(&g, "an entry lands");
        (tmp, g)
    }

    const ENTRY: &str = "graph/entries/demo/2026-01/20260102-aaaaaa.md";

    fn write(root: &std::path::Path, rel: &str, text: &str) {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    fn commit(g: &Git, msg: &str) -> String {
        g.run(&["add", "-A"]).unwrap();
        g.run(&["commit", "-q", "-m", msg]).unwrap();
        g.run(&["rev-parse", "HEAD"]).unwrap()
    }

    fn reword(tmp: &tempfile::TempDir, g: &Git, from: &str, to: &str) -> String {
        let p = tmp.path().join(ENTRY);
        let t = std::fs::read_to_string(&p).unwrap().replace(from, to);
        std::fs::write(&p, t).unwrap();
        commit(g, "reword")
    }

    #[test]
    fn a_changed_entry_is_red_with_no_record() {
        let (tmp, g) = log_with_entry();
        reword(&tmp, &g, "rule: Paint the shed blue.", "rule: Paint the shed blue, both coats.");
        let v = entries_never_changed(&g, "HEAD");
        assert_eq!(v.len(), 1, "{v:?}");
        assert!(v[0].contains("changed after it landed"), "{v:?}");
    }

    #[test]
    fn a_record_excuses_exactly_one_rule_line_change() {
        let (tmp, g) = log_with_entry();
        let sha = reword(&tmp, &g, "rule: Paint the shed blue.", "rule: Paint the shed blue, both coats.");
        write(tmp.path(), AMENDED, &format!("# past mistakes\n{ENTRY} {sha} the rule said less than the words\n"));
        commit(&g, "record it");
        assert!(entries_never_changed(&g, "HEAD").is_empty(), "{:?}", entries_never_changed(&g, "HEAD"));
        // A second change to the same entry, after it, stays red.
        reword(&tmp, &g, "both coats", "three coats");
        let v = entries_never_changed(&g, "HEAD");
        assert_eq!(v.len(), 1, "{v:?}");
        assert!(v[0].contains("entries are written once"), "{v:?}");
    }

    #[test]
    fn a_record_never_excuses_the_words_or_the_header() {
        for (from, to) in [
            ("\npaint the shed blue\n", "\npaint the shed green\n"),
            ("said: 2026-01-02", "said: 2026-01-03"),
            ("by: Someone", "by: Someone else"),
            ("about: demo.thing", "about: demo.other"),
        ] {
            let (tmp, g) = log_with_entry();
            let sha = reword(&tmp, &g, from, to);
            write(tmp.path(), AMENDED, &format!("{ENTRY} {sha} trying to excuse it\n"));
            commit(&g, "record it");
            let v = entries_never_changed(&g, "HEAD");
            assert_eq!(v.len(), 1, "{from}: {v:?}");
            assert!(v[0].contains("can't excuse it"), "{from}: {v:?}");
        }
        // Nor the rule line changed together with anything else.
        let (tmp, g) = log_with_entry();
        let p = tmp.path().join(ENTRY);
        let t = std::fs::read_to_string(&p).unwrap().replace("Paint the shed blue.", "Paint it.").replace("by: Someone", "by: Another");
        std::fs::write(&p, t).unwrap();
        let sha = commit(&g, "two lines");
        write(tmp.path(), AMENDED, &format!("{ENTRY} {sha} two lines at once\n"));
        commit(&g, "record it");
        assert!(entries_never_changed(&g, "HEAD")[0].contains("more than its rule: line"));
    }

    #[test]
    fn a_record_never_excuses_a_removed_or_renamed_entry() {
        let (tmp, g) = log_with_entry();
        g.run(&["rm", "-q", ENTRY]).unwrap();
        let sha = commit(&g, "remove");
        write(tmp.path(), AMENDED, &format!("{ENTRY} {sha} it was wrong\n"));
        commit(&g, "record it");
        let v = entries_never_changed(&g, "HEAD");
        assert_eq!(v.len(), 1, "{v:?}");
        assert!(v[0].contains("can't excuse it"), "{v:?}");
    }

    #[test]
    fn a_record_that_matches_no_change_is_red() {
        let (tmp, g) = log_with_entry();
        let first = g.run(&["rev-parse", "HEAD"]).unwrap();
        write(tmp.path(), AMENDED, &format!("{ENTRY} {first} the commit that added it, not a change\n"));
        commit(&g, "record it");
        let v = entries_never_changed(&g, "HEAD");
        assert_eq!(v.len(), 1, "{v:?}");
        assert!(v[0].contains("names no change to that entry"), "{v:?}");
        // And a short sha, a missing why or a path outside entries is refused as a line.
        for bad in [format!("{ENTRY} {}", &first[..8]), format!("{ENTRY} {first}"), format!("notes/x.md {first} why")] {
            let (tmp, g) = log_with_entry();
            write(tmp.path(), AMENDED, &format!("{bad}\n"));
            commit(&g, "a bad line");
            let v = entries_never_changed(&g, "HEAD");
            assert!(v.iter().any(|x| x.contains("one change each")), "{bad}: {v:?}");
        }
    }

    #[test]
    fn waits_lines_replace_old_ones() {
        let t = "# p\n\n## Waits on Felix\n- old ask\n- Rules graph clash/x: q (between a and b; asked 2026-11-04)\n\n## Traps\n- t\n";
        let s = with_waits(t, &["- Rules graph clash/y: q2 (between c and d; asked 2026-11-05)".into()]);
        assert_eq!(
            s,
            "# p\n\n## Waits on Felix\n- Rules graph clash/y: q2 (between c and d; asked 2026-11-05)\n- old ask\n\n## Traps\n- t\n"
        );
        assert_eq!(with_waits(&s, &[]), "# p\n\n## Waits on Felix\n- old ask\n\n## Traps\n- t\n");
    }
}

#[cfg(test)]
mod bench {
    /// `ABOT_BENCH_LOG=<log dir> cargo test --release time_replay -- --ignored --nocapture`:
    /// the replay the engine was chosen on (docs/rules-graph.md).
    #[test]
    #[ignore]
    fn time_replay() {
        let dir = std::path::PathBuf::from(std::env::var("ABOT_BENCH_LOG").expect("ABOT_BENCH_LOG"));
        let src = super::Source::Dir(dir);
        let n = 200;
        let t = std::time::Instant::now();
        let mut roots = 0;
        let mut entries = 0;
        for _ in 0..n {
            let g = super::graph::load(&src, None).unwrap();
            roots = g.roots.len();
            entries = g.entries.len();
        }
        let load = t.elapsed() / n;
        let mut g = super::graph::load(&src, None).unwrap();
        let t = std::time::Instant::now();
        super::graph::resolve(&mut g, None, "", "").unwrap();
        let resolve = t.elapsed();
        let t = std::time::Instant::now();
        let p = super::check(&src);
        let check = t.elapsed();
        println!("abot fold: {entries} entries read and folded to {roots} roots: {load:?} per run; facts from stored answers: {resolve:?}; full land check: {check:?} ({} problems)", p.len());
    }
}
