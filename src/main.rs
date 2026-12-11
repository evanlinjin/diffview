mod batch;
mod bench;
mod claude;
mod diff;
mod gh;
mod highlight;
mod list;
mod lsp;
mod md;
mod merge;
mod pane;
mod replace;
mod theme;
mod todo;
mod view;

use anyhow::Context;
use std::path::{Path, PathBuf};

const USAGE: &str = "usage: dv [base | PR | list] [-p N] [-f] [-w [-b]]
  dv               diff working tree vs merge-base of the PR's base (or origin/HEAD)
  dv main          ... vs merge-base of main
  dv 123           review PR 123 (gh pr checkout 123 first); same as -p 123 / --pr 123
  dv list          pick from the open PRs; Enter reviews one with the flags given here
                   (dv list -wb: each in a worktree on its branch), q goes back to the list
  dv issues        the open issues (dv list's, I I there): Claude triages them
  dv review-info   for Claude Code (or any tool) writing a review dv shows: the review
                   file's path, and the base and head of the diff dv shows (of PR N with -p N)
  dv review-check  check that file's comments against the diff (exit 1 on errors)
  dv review-comments  for Claude: the PR's review comments on GitHub, as JSON (ids, lines,
                   who, what), to answer them in its review (read only)
  dv rerun-failed  for Claude fixing CI: rerun the failed jobs on the PR's head (only those)
  dv cargo [+T] …  for Claude: cargo check/build/test/clippy/doc/bench/fmt --check on any
                   toolchain T; a bench with the machine to itself (builds wait for it)
  dv scratch R     for Claude: a checkout of commit R of its own (detached) to try things in;
                   `dv scratch --rm <dir>` removes one (else they go after a day)
  dv repo-file O/R[@REF] P  for Claude: file P of public GitHub repo O/R (at REF), or a
                   directory's entries (`.`: the top), read only
  dv amend C [F…] [-F M | -m MSG]  fold what isn't committed (in files F) into the branch's
                   commit C, and/or give it the message in file M, or MSG (a backup branch first)
  dv replace 123 [124 …]   Claude drafts a replacement for those PRs, unpublished, on
                   branch dv/replace-123 in a worktree <repo>-replace-123 (dv list's
                   drafts tab shows it)
  dv replace-info  for Claude: the replacement checked out here (its record, what it replaces)
  dv install-skill install the dv-review skill for Claude Code (~/.claude/skills/dv-review)
  dv version       print dv's version (also --version, -V)
  -f, --force      with a PR: reset its local branch to the PR head when you're not on it (drops
                   its local commits); on it, or in its worktree, commits made there are kept
  -w, --worktree   with a PR: check it out in a worktree next to the repo, <repo>-123
                   (created or updated, detached at the PR head), and review it there
  -b, --branch     with -w: check out the PR's branch there instead (tracking it, so you can
                   push to the PR); git won't if that branch is checked out elsewhere
  --rm             remove the PR's worktree (dv 123 --rm); -f if it has local changes.
                   A -b branch is kept, in case it has unpushed commits
  --no-mouse       leave the mouse to the terminal (dv: wheel scrolls, click moves, drag selects)
  short flags combine: dv 123 -wb   (worktree on the PR's branch)";

/// What dv is doing before its screen is up, on one line that each step overwrites (only on
/// a terminal, so piped output stays clean). `None` clears it.
pub(crate) fn progress(msg: Option<&str>) {
    use std::io::IsTerminal;
    if std::io::stderr().is_terminal() {
        match msg {
            Some(m) => eprint!("\r\x1b[2Kdv: {m}…"),
            None => eprint!("\r\x1b[2K"),
        }
    }
}

#[derive(Debug, Default, PartialEq)]
struct Opts {
    base: Option<String>,
    pr: Option<u64>,
    force: bool,
    worktree: bool,
    branch: bool,
    rm: bool,
    no_mouse: bool,
    list: bool,
    /// review-info / review-check / install-skill / replace / replace-info / version
    cmd: Option<&'static str>,
    /// More PR numbers after the first (`dv replace 12 15`).
    more: Vec<u64>,
    /// `dv amend`'s commit and files.
    rest: Vec<String>,
    /// `dv issues`: dv list, on the issues.
    issues: bool,
    help: bool,
}

impl Opts {
    /// The flags a PR from `dv list` opens with, as typed: "-wbf".
    fn flags(&self) -> String {
        let on: String = [(self.worktree, 'w'), (self.branch, 'b'), (self.force, 'f')].iter().filter(|f| f.0).map(|f| f.1).collect();
        if on.is_empty() { on } else { format!("-{on}") }
    }
}

/// Parse args: `-wbf` bundles short flags, `--pr=N` works like `--pr N`, and a bare number is a
/// PR (base branches are never all digits).
fn parse_args(args: impl IntoIterator<Item = String>) -> anyhow::Result<Opts> {
    let mut expanded = vec![];
    // (After a command taking what follows as its own, `dv repo-file o/r -x.txt`: as given.)
    let mut theirs = false;
    for a in args {
        if theirs {
            expanded.push(a);
            continue;
        }
        theirs = matches!(a.as_str(), "amend" | "cargo" | "scratch" | "repo-file");
        // (Only `--pr` takes a value: `--no-mouse=1` is no flag, not one and a PR. `-p12` too.)
        match a.split_once('=') {
            Some(("--pr", v)) => expanded.extend(["--pr".into(), v.to_owned()]),
            _ if a.len() > 2 && a.starts_with("-p") && a[2..].bytes().all(|b| b.is_ascii_digit()) => expanded.extend(["-p".into(), a[2..].to_owned()]),
            _ if a.starts_with('-') && !a.starts_with("--") && a.len() > 2 => {
                expanded.extend(a[1..].chars().map(|c| format!("-{c}")));
            }
            _ => expanded.push(a),
        }
    }
    let mut o = Opts::default();
    let mut args = expanded.into_iter();
    let num = |v: Option<String>| -> anyhow::Result<u64> { v.context("--pr needs a number")?.trim_start_matches('#').parse().context("--pr needs a number") };
    while let Some(a) = args.next() {
        // (`#123`, as GitHub writes it: the PR.)
        let a = match a.strip_prefix('#') {
            Some(n) if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) => n.to_owned(),
            _ => a,
        };
        match a.as_str() {
            "-h" | "--help" => o.help = true,
            "version" | "--version" | "-V" => o.cmd = Some("version"),
            "-p" | "--pr" => {
                let n = num(args.next())?;
                anyhow::ensure!(o.pr.is_none_or(|p| p == n), "one PR at a time ({} and {n})", o.pr.unwrap_or_default());
                o.pr = Some(n)
            }
            "-f" | "--force" => o.force = true,
            "-w" | "--worktree" => o.worktree = true,
            "-b" | "--branch" => o.branch = true,
            "--rm" | "--remove" => o.rm = true,
            "--no-mouse" => o.no_mouse = true,
            "list" => o.list = true,
            "issues" => (o.list, o.issues) = (true, true),
            "review-info" => o.cmd = Some("review-info"),
            "review-check" => o.cmd = Some("review-check"),
            "review-comments" => o.cmd = Some("review-comments"),
            "rerun-failed" => o.cmd = Some("rerun-failed"),
            "amend" => (o.cmd, o.rest) = (Some("amend"), args.by_ref().collect()),
            "cargo" => (o.cmd, o.rest) = (Some("cargo"), args.by_ref().collect()),
            "scratch" => (o.cmd, o.rest) = (Some("scratch"), args.by_ref().collect()),
            "repo-file" => (o.cmd, o.rest) = (Some("repo-file"), args.by_ref().collect()),
            "install-skill" => o.cmd = Some("install-skill"),
            "replace" => o.cmd = Some("replace"),
            "replace-info" => o.cmd = Some("replace-info"),
            // For `dv list`'s batch reviews: a process of its own, as it changes directory.
            "prepare-worktree" => o.cmd = Some("prepare-worktree"),
            "merge-run" => o.cmd = Some("merge-run"),
            _ if a.starts_with('-') => anyhow::bail!("unknown flag {a}\n{USAGE}"),
            _ if !a.is_empty() && a.bytes().all(|b| b.is_ascii_digit()) && o.pr.is_some() && o.cmd == Some("replace") => {
                o.more.push(num(Some(a))?)
            }
            _ if !a.is_empty() && a.bytes().all(|b| b.is_ascii_digit()) => {
                anyhow::ensure!(o.pr.is_none(), "one PR at a time ({} and {a})", o.pr.unwrap_or_default());
                o.pr = Some(num(Some(a))?)
            }
            _ => o.base = Some(a),
        }
    }
    // What goes with what, said before anything's done (a remote asked for, say).
    // (`prepare-worktree -b`: dv list's run on the PR's branch.)
    anyhow::ensure!(!o.branch || o.worktree || o.cmd == Some("prepare-worktree"), "--branch goes with --worktree (plain --pr already checks out a branch)\n{USAGE}");
    anyhow::ensure!(!o.worktree || o.list || (o.pr.is_some() && o.cmd.is_none()), "--worktree needs a PR, e.g. `dv 123 -w`\n{USAGE}");
    anyhow::ensure!(!o.rm || (o.pr.is_some() && !o.list && o.cmd.is_none()), "--rm goes with a PR number, e.g. `dv 123 --rm`\n{USAGE}");
    anyhow::ensure!(!o.list || o.pr.is_none(), "dv list picks the PR itself\n{USAGE}");
    Ok(o)
}

/// `dv amend`'s message (its flag taken out of `rest`): `-m MSG`, or `-F FILE`'s (read here,
/// from where it was given); one at most, not empty.
fn amend_message(rest: &mut Vec<String>) -> Option<anyhow::Result<String>> {
    let flag = |a: &String| ["-F", "--file", "-m", "--message"].contains(&a.as_str());
    let i = rest.iter().position(flag)?;
    let inline = matches!(rest[i].as_str(), "-m" | "--message");
    let Some(v) = rest.get(i + 1).cloned() else { return Some(Err(anyhow::anyhow!("{} needs the commit's new message", rest[i]))) };
    rest.drain(i..i + 2);
    Some((|| {
        anyhow::ensure!(!rest.iter().any(flag), "one message at a time (-m or -F, once)");
        let m = if inline { v.clone() } else { std::fs::read_to_string(&v).with_context(|| format!("reading {v}"))? };
        anyhow::ensure!(!m.trim().is_empty(), "no message to give the commit{}", if inline { String::new() } else { format!(" ({v} is empty)") });
        Ok(m)
    })())
}

#[test]
fn amend_takes_one_message() {
    let mut rest: Vec<String> = ["abc", "-m", "fix: it", "src/a.rs"].map(String::from).into();
    assert_eq!(amend_message(&mut rest).unwrap().unwrap(), "fix: it");
    assert_eq!(rest, ["abc", "src/a.rs"]);
    let f = std::env::temp_dir().join(format!("dv-amend-msg-{}", std::process::id()));
    std::fs::write(&f, "fix: from a file").unwrap();
    let mut rest: Vec<String> = vec!["abc".into(), "--file".into(), f.to_string_lossy().into()];
    assert_eq!(amend_message(&mut rest).unwrap().unwrap(), "fix: from a file");
    _ = std::fs::remove_file(f);
    assert!(amend_message(&mut vec!["abc".into()]).is_none());
    assert!(amend_message(&mut ["abc", "-m"].map(String::from).into()).unwrap().is_err());
    assert!(amend_message(&mut ["abc", "-m", " "].map(String::from).into()).unwrap().is_err());
    assert!(amend_message(&mut ["abc", "-F", "a", "-m", "b"].map(String::from).into()).unwrap().is_err());
}

fn main() -> anyhow::Result<()> {
    let res = run();
    progress(None); // an error goes on its own line
    res
}

/// Read in part (`dv review-comments | head`): ended as other tools are, quietly, not a panic
/// on the next print. Only for what just prints: dv's screen and its runs write to children
/// (rust-analyzer, gh) that may be gone, which is no reason to end.
fn quiet_on_broken_pipe() {
    #[cfg(unix)]
    {
        unsafe extern "C" {
            fn signal(sig: i32, handler: usize) -> usize;
        }
        const SIGPIPE: i32 = 13;
        const SIG_DFL: usize = 0;
        // SAFETY: restores the default action before any thread starts; nothing else here
        // handles SIGPIPE.
        unsafe { signal(SIGPIPE, SIG_DFL) };
    }
}

fn run() -> anyhow::Result<()> {
    let mut o = parse_args(std::env::args().skip(1))?;
    view::MOUSE.store(!o.no_mouse, std::sync::atomic::Ordering::Relaxed);
    if o.help || matches!(o.cmd, Some("version" | "review-info" | "review-check" | "review-comments" | "rerun-failed" | "replace-info" | "scratch" | "repo-file")) {
        quiet_on_broken_pipe();
    }
    if o.help {
        println!("{USAGE}");
        return Ok(());
    }
    if o.cmd == Some("version") {
        println!("dv {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    // Where it's run (a crate of its own in a subdirectory, say), needing nothing of dv's.
    if o.cmd == Some("cargo") {
        std::process::exit(checked_cargo(&o.rest)?);
    }
    // Another repo's file, as it is (no newline added): needing no repo here, nor dv's skill.
    if o.cmd == Some("repo-file") {
        let [repo, path] = o.rest.as_slice() else {
            anyhow::bail!("dv repo-file <owner/repo[@ref]> <path> (a path with spaces: quote it; `.`: the top)")
        };
        let text = gh::repo_file(repo, path)?;
        return Ok(std::io::Write::write_all(&mut std::io::stdout(), text.as_bytes())?);
    }
    if let Some(n) = o.pr.filter(|_| o.rm) {
        return remove_worktree(n, o.force).map(|m| println!("{m}"));
    }
    // `dv amend`'s files as git names them, from the repo's root (where dv goes next): those
    // changed of the ones given (`./a`, `../b`, a dir, a glob).
    // Its `-F <file>` (read here, from where it was given) or `-m <message>`: the commit's new
    // message.
    let message = (o.cmd == Some("amend")).then(|| amend_message(&mut o.rest)).flatten().transpose()?;
    if o.cmd == Some("amend") && o.rest.len() > 1 {
        let mut args = vec!["diff", "HEAD", "--name-only", "--no-renames", "--no-relative", "-z", "--"];
        args.extend(o.rest[1..].iter().map(String::as_str));
        let names = diff::git(&args)?;
        let names: Vec<String> = names.split('\0').filter(|n| !n.is_empty()).map(str::to_owned).collect();
        anyhow::ensure!(!names.is_empty(), "nothing uncommitted in {}", o.rest[1..].join(" "));
        o.rest.truncate(1);
        o.rest.extend(names);
    }
    let root = PathBuf::from(diff::git(&["rev-parse", "--show-toplevel"])?.trim());
    std::env::set_current_dir(&root)?;
    // An installed skill follows this dv (its review files, its keys): an older one would
    // have Claude work to rules this dv doesn't follow.
    if o.cmd != Some("install-skill") && claude::update_skill() {
        progress(Some("updated Claude's dv-review skill to this dv's"));
    }
    match o.cmd {
        Some("install-skill") => return install_skill(),
        // (A merge's pane: the script, holding the merge lock for its whole run.)
        Some("merge-run") => {
            let st = merge::run_locked(o.pr.context("merge-run needs a PR number")?)?;
            std::process::exit(st.code().unwrap_or(1));
        }
        Some("prepare-worktree") => {
            let n = o.pr.context("prepare-worktree needs a PR number")?;
            let known = gh::pr(Some(n)).ok();
            // (A run's checkout is a worktree dv made, never one of yours on its branch, the main one,
        // say: where you work, and where dv list doesn't look for what's left to push.)
        if let Some(other) = known.as_ref().filter(|_| o.branch).and_then(worktree_on_branch) {
            let (main, _) = worktree_dir(n)?;
            anyhow::ensure!(dv_worktree(&main, &other), "#{n}'s branch is checked out in {}: Claude works in a worktree of its own (switch that checkout off it, or ask Claude there yourself)", other.display());
        }
        let (dir, note) = enter_worktree(n, o.branch, false, known.as_ref())?; // -b: it's on the PR's branch; keep it so
            // (Its note, why it's not at the PR's head, if it isn't, on the next line.)
            println!("{}\n{}", dir.display(), note.unwrap_or_default());
            return Ok(());
        }
        Some("replace-info") => return replace::info(),
        Some("scratch") => return scratch(&o.rest).map(|m| println!("{m}")),
        Some("amend") => {
            // The branch's own commits are those over the base dv diffs against (`review-info`'s).
            let base = diff_base(&o, gh::pr(None).ok().as_ref(), false)?;
            println!("{}", view::fold_cli(&o.rest, message.as_deref(), &base)?);
            return Ok(());
        }
        Some("replace") => {
            let prs: Vec<u64> = o.pr.into_iter().chain(o.more.iter().copied()).collect();
            anyhow::ensure!(!prs.is_empty(), "dv replace needs the PRs to replace, e.g. `dv replace 123`");
            let prs = replace::target(&prs);
            eprintln!("Claude is drafting {} (dv list's drafts tab shows it)…", replace::label(prs[0]));
            let took = replace::draft(&prs, &root, "", || {})?;
            // (Blocked, said as its card says it: not "drafted".)
            match replace::load(prs[0]).ok().and_then(|r| r.blocked_note("`dv replace` again")) {
                Some(b) => println!("{}: {b}", replace::label(prs[0])),
                None => println!("drafted ({took}): `dv list`, drafts tab, or {}", worktree_dir_named(&root, &replace::name(prs[0]))?.display()),
            }
            return Ok(());
        }
        Some(cmd) => return review_file(cmd, &o),
        None => {}
    }
    // Which remote is GitHub's, asked once here if nothing says (several remotes).
    diff::ensure_remote()?;
    // Where the list lives and a PR is checked out: where it's started, but never one of dv's
    // own worktrees (`<repo>-…`, a PR's, a replacement's: removed by a merge, say; another PR
    // checked out over one, taken for its own): the main checkout then. (A PR with a worktree
    // of its own opens there still: `review`.)
    let root = match o.list || o.pr.is_some() {
        true => {
            let main = main_checkout(&root)?;
            let root = if dv_worktree(&main, &root) { main } else { root };
            std::env::set_current_dir(&root)?;
            root
        }
        false => root,
    };
    if o.list {
        return pick_and_review(&o, &root);
    }
    let (wt, res) = review(&o, o.pr, None)?;
    if let Ok(Some(n)) = res {
        std::env::set_current_dir(&root)?; // out of the worktree it may remove
        eprintln!("{}", merge::merge(n, false)?);
        return Ok(());
    }
    if let Some(dir) = wt {
        match diff::git(&["branch", "--show-current"]).map(|b| b.trim().to_owned()) {
            Ok(b) if !b.is_empty() => eprintln!("PR checked out in {} on branch {b}", dir.display()),
            _ => eprintln!("PR checked out in {}", dir.display()),
        }
    }
    res.map(drop)
}

/// `dv list`: review the picked PR with `o`'s flags, then back to the list, until `q` there.
fn pick_and_review(o: &Opts, root: &Path) -> anyhow::Result<()> {
    let mut list = list::List::new(o.flags());
    let mut issues = list::issues::Issues::new();
    let mut on_issues = o.issues;
    loop {
        let mut term = view::init_terminal();
        // The issues (`dv issues`, `I I`): until you quit there or go back to the PRs.
        if on_issues {
            let res = issues.run(&mut term);
            view::restore_terminal();
            match res? {
                list::issues::IssuesDo::Quit => return Ok(()),
                list::issues::IssuesDo::Prs => on_issues = false,
                // An issue (Enter on its card): in the PR view, then back to the issues.
                list::issues::IssuesDo::Issue(n) => {
                    if let Some(m) = issue_back(o, n, root)? {
                        issues.msg = m;
                    }
                }
            }
            continue;
        }
        let picked = list.run(&mut term);
        view::restore_terminal();
        let Some(pick) = picked? else { return Ok(()) };
        if pick.issues {
            on_issues = true;
            continue;
        }
        let n = pick.number;
        if pick.merge {
            list.msg = merge::merge(n, view::in_zellij()).unwrap_or_else(|e| format!("not merged: {e:#}"));
            std::env::set_current_dir(root)?;
            continue;
        }
        if pick.replacement {
            let res = review_replacement(n, root);
            progress(None);
            std::env::set_current_dir(root)?;
            match res {
                Ok(Some(merged)) => list.msg = merged,
                Ok(None) => {}
                Err(e) => list.msg = format!("{}: {e:#}", replace::label(n)),
            }
            continue;
        }
        if let Some(m) = review_back(o, n, pick.pr, root)? {
            list.msg = m;
        }
    }
}

/// Review PR `n` from a list (`known`: as the list has it), then back in `root`: what to say
/// there, if anything (it failed; `Space g` → merge, from the review: merged, or why not).
fn review_back(o: &Opts, n: u64, known: Option<gh::Pr>, root: &Path) -> anyhow::Result<Option<String>> {
    Ok(match review_in(o, n, known, root)? {
        Err(e) => Some(format!("{e:#}")),
        Ok(Some(m)) => Some(merge_from(m, root)),
        Ok(None) => None,
    })
}

/// Review PR `n` as `o` says, then back in `here` (the outer error: not back); what it came
/// to: the merge asked there, for the caller to make once its views are done (a merge switches
/// the checkout: never under one).
fn review_in(o: &Opts, n: u64, known: Option<gh::Pr>, here: &Path) -> anyhow::Result<anyhow::Result<Option<u64>>> {
    let res = review(o, Some(n), known).and_then(|(_, res)| res);
    progress(None);
    // (A worktree review leaves us in the worktree.)
    std::env::set_current_dir(here).with_context(|| format!("back to {}", here.display()))?;
    Ok(res.with_context(|| format!("PR #{n}")))
}

/// PR `n`, a link to it followed from a PR's view (checked out in `here`): reviewed in a
/// worktree of its own (this checkout's left as it is), then back here (`review_in`). One made
/// for it goes again as you come back, if nothing in it would be lost (`remove_worktree`
/// refuses: changes, commits not on the PR, Claude at work there).
fn linked_pr(n: u64, here: &Path) -> anyhow::Result<anyhow::Result<Option<u64>>> {
    // (Not there before, there after: made for it. A published replacement's opens in its
    // draft's, never this.)
    let own = worktree_dir(n).ok().map(|w| w.1).filter(|d| !d.exists());
    let res = review_in(&Opts { worktree: true, ..Opts::default() }, n, None, here);
    if let Some(d) = own.filter(|d| d.exists() && res.is_ok()) {
        progress(Some(&format!("removing {}", d.display())));
        _ = remove_worktree(n, false);
        progress(None);
    }
    res
}

/// Issue `n` in the PR view (from dv's issues), a PR a link there goes to reviewed as dv list
/// does (then back to the issue, as it was); what to say back in the list.
fn issue_back(o: &Opts, n: u64, root: &Path) -> anyhow::Result<Option<String>> {
    let mut app = match view::App::open_issue(n) {
        Ok(a) => a,
        // (A PR's number: that PR, as a link to it opens it.)
        Err(_) if gh::is_pr(n) => return review_back(o, n, None, root),
        // (It says which: "loading issue #N: …".)
        Err(e) => return Ok(Some(format!("{e:#}"))),
    };
    let mut term = view::init_terminal();
    let res = run_view(&mut app, &mut term, &mut |p| review_in(o, p, None, root));
    view::restore_terminal();
    res?;
    Ok(app.merge.map(|m| merge_from(m, root)))
}

/// Review replacement `id` in dv, in its worktree: its diff against its base, and in the top
/// section, what it replaces and Claude's drafts.
fn review_replacement(id: u64, root: &Path) -> anyhow::Result<Option<String>> {
    let mut term = view::init_terminal();
    let res = replacement_view(id, root, &mut term);
    view::restore_terminal();
    Ok(res?.map(|n| merge_from(n, root)))
}

/// Merge PR `n` (`Space g`), from the main checkout `root`, as `dv list` merges: what it came to.
fn merge_from(n: u64, root: &Path) -> String {
    match std::env::set_current_dir(root) {
        Ok(()) => merge::merge(n, view::in_zellij()).unwrap_or_else(|e| format!("not merged: {e:#}")),
        Err(e) => format!("not merged: back to {}: {e}", root.display()),
    }
}

/// `app` on `term`, and what it hands over meanwhile (an issue a link goes to, in a view of its
/// own; the PR's replacement, in its own): shown, then back to it, as it was. What goes wrong
/// in what it hands over is said there, not an end to it, unless it's not back where this
/// view is: then this ends too (the terminal's the caller's to
/// restore). A PR a link goes to (`HandOff::Pr`) is reviewed with `review` (`review_in`), the
/// terminal let go meanwhile, then back to the view that asked, as it was (never dropped: what
/// you write beside it is still sent). A PR to merge (`merge`, asked in what it handed over
/// too) is left asked, for the caller.
type Review<'a> = dyn FnMut(u64) -> anyhow::Result<anyhow::Result<Option<u64>>> + 'a;
fn run_view(app: &mut view::App, term: &mut ratatui::DefaultTerminal, review: &mut Review) -> anyhow::Result<()> {
    loop {
        // (What was drawn over it meanwhile, and loading lines: all drawn anew.)
        _ = term.clear();
        app.run(term)?;
        let Some(to) = app.hand_off.take() else { return Ok(()) };
        // What each came to: the merge asked there (as every merge is, made by this view's
        // caller once it's done: never under a view, as a merge switches its checkout), or what
        // went wrong, said here. Not back where this view is: it ends (it'd work in another's
        // checkout).
        let shown: anyhow::Result<Option<u64>> = match to {
            view::HandOff::Pr(p) => {
                view::restore_terminal();
                let res = review(p);
                *term = view::init_terminal();
                res?
            }
            // An issue: in the PR view too, its own, as it was when it comes back; a PR its link
            // goes to, reviewed as this view's are.
            view::HandOff::Issue(n) => match view::App::open_issue(n) {
                Ok(mut a) => {
                    run_view(&mut a, term, review)?;
                    Ok(a.merge)
                }
                Err(e) => Err(e).with_context(|| format!("#{n}")),
            },
            view::HandOff::Replacement(id) => {
                let here = std::env::current_dir()?;
                let shown = main_checkout(&here).and_then(|root| replacement_view(id, &root, term));
                std::env::set_current_dir(&here).with_context(|| format!("back to {}", here.display()))?;
                shown.with_context(|| replace::label(id))
            }
        };
        match shown {
            Ok(Some(n)) => app.merge_asked(n),
            Ok(None) => {}
            Err(e) => app.notice(format!("{e:#}")),
        }
    }
}

/// A replacement's view, in its worktree (left there), on `term`; the PR it ended as, if you
/// asked to merge it (`Space g`, published before or in the view), for the caller to merge.
fn replacement_view(id: u64, root: &Path, term: &mut ratatui::DefaultTerminal) -> anyhow::Result<Option<u64>> {
    let r = replace::load(id)?;
    // (Its drafting marked before its checkout's made: a moment. Its checkout gone: made again,
    // on its branch.)
    anyhow::ensure!(worktree_dir_named(root, &replace::name(id))?.exists() || r.at_work().is_none(), "Claude is still setting up its checkout: again in a moment");
    let dir = replace::worktree(&r, root)?;
    std::env::set_current_dir(&dir)?;
    // Published: it's that PR (its comments, CI, review), its base the PR's (retargeted, too),
    // as any PR's view has it; else the draft's.
    let pr = r.published.and_then(|n| gh::pr(Some(n)).ok());
    let follow = crate::diff::remote_branch(pr.as_ref().map_or(&r.base, |p| &p.base));
    let base = match &pr {
        Some(p) => diff_base(&Opts::default(), Some(p), true)?,
        None => diff::merge_base(Some(&follow))?,
    };
    let mut app = view::App::new(base, pr)?;
    // Its base followed as a PR's is: a rebase (a redraft's, publishing's) moves the diff's base.
    app.follow_base = Some(follow);
    progress(None);
    run_view(&mut app, term, &mut |p| linked_pr(p, &dir))?;
    Ok(app.merge)
}

/// Check PR `n` out as `o` says and review it. The outer error is setup (checkout, diff); the
/// inner one is from the TUI, which the worktree note is printed after; its PR: you asked to
/// merge it (`Space g`), which is for the caller to do, out of the review.
/// `known`: PR `pr_num` as GitHub has it, if that's just been looked up (`dv list`).
fn review(o: &Opts, pr_num: Option<u64>, known: Option<gh::Pr>) -> anyhow::Result<(Option<PathBuf>, anyhow::Result<Option<u64>>)> {
    // A PR with a worktree already (`<repo>-N`) opens there, as it was made: its branch can't
    // be checked out here too, and that's where you were reviewing it. (Not when you ask for
    // one, `dv N -w`: made your way. A list's flags are for one it makes.)
    let found = pr_num.filter(|_| !o.worktree || o.pr.is_none()).and_then(|n| {
        // (Or its one checkout, a published replacement's worktree, on its branch.)
        let rep = pr_checkout(n).ok().filter(|d| worktree_dir(n).is_ok_and(|(_, own)| own != *d)).map(|d| (n, d, Some(String::new()))); // (on its branch: `enter_worktree`)
        rep.or_else(|| pr_worktrees().into_iter().find(|w| w.0 == n))
    });
    let adjusted;
    let o = match found {
        Some((_, dir, branch)) => {
            progress(Some(&format!("PR has a worktree at {}; opening it there", dir.display())));
            adjusted = Opts { worktree: true, branch: branch.is_some(), base: o.base.clone(), force: o.force, ..Opts::default() };
            &adjusted
        }
        None => o,
    };
    // The PR first, when it's given: its head says whether there's anything to check out.
    progress(Some("looking up the PR"));
    let known = known.filter(|p| Some(p.number) == pr_num).or_else(|| pr_num.and_then(|n| gh::pr(Some(n)).ok()));
    let (wt, note) = match (pr_num, o.worktree) {
        (Some(n), true) => {
            let (dir, note) = enter_worktree(n, o.branch, o.force, known.as_ref())?;
            (Some(dir), note)
        }
        (Some(_), false) if known.as_ref().is_some_and(|p| at_head(p, false)) => (None, None),
        (Some(n), false) => {
            progress(Some(&format!("checking out PR #{n}")));
            (None, checkout_or_keep(n, o.force, false, None)?)
        }
        (None, _) => (None, None),
    };
    // Comments only load when the branch has a PR; plain local diffs still work without one.
    let pr = known.or_else(|| gh::pr(pr_num).ok());
    let base = diff_base(o, pr.as_ref(), pr_num.is_some())?;
    // The branch the base follows (not one you named): a rebase onto it moves the diff's base.
    let follow = pr.as_ref().filter(|_| o.base.is_none()).map(|p| crate::diff::remote_branch(&p.base));
    let app = view::App::new(base, pr);
    progress(None);
    let mut app = app?;
    app.follow_base = follow;
    if let Some(n) = note {
        app.notice(n);
    }
    let here = std::env::current_dir()?;
    let mut term = view::init_terminal();
    let res = run_view(&mut app, &mut term, &mut |p| linked_pr(p, &here));
    view::restore_terminal();
    Ok((wt, res.map(|_| app.merge)))
}

/// The commit the diff starts from: the merge-base with the given base, else the PR's base
/// (its commit if it's here, else its branch, fetched first), else origin/HEAD.
fn diff_base(o: &Opts, pr: Option<&gh::Pr>, named: bool) -> anyhow::Result<String> {
    // An unpublished draft (no PR on GitHub; one found for its branch would be another's), no PR
    // named (`named`: one asked for, or picked): its record's base.
    if o.base.is_none()
        && !named
        && let Some(b) = replace::base_here()
    {
        return b;
    }
    let mut base = o.base.clone();
    if let (Some(p), None) = (pr, &base) {
        let here = !p.base_oid.is_empty() && diff::git(&["cat-file", "-e", &format!("{}^{{commit}}", p.base_oid)]).is_ok();
        base = Some(match here {
            true => p.base_oid.clone(),
            false => {
                progress(Some(&format!("fetching {}/{}", crate::diff::remote(), p.base)));
                _ = diff::git(&["fetch", "-q", &crate::diff::remote(), &p.base]);
                crate::diff::remote_branch(&p.base)
            }
        });
    }
    diff::merge_base(base.as_deref())
}

/// `dv review-info` / `dv review-check`, for the current checkout (or PR `-p N`), no checkout.
fn review_file(cmd: &str, o: &Opts) -> anyhow::Result<()> {
    // (Claude may run this when fixing CI, not `gh run rerun`: that could rerun anything. On
    // the head as GitHub has it now.)
    if cmd == "rerun-failed" {
        let p = gh::pr(o.pr).ok().context("no PR here (dv rerun-failed -p N for PR N)")?;
        println!("{}", gh::rerun(&p.head_oid, false)?);
        return Ok(());
    }
    // An issue dv ran Claude on (`claude::ISSUE_ENV`): its file, no code (its comments are on
    // no lines: checked as they are).
    if let Some(n) = std::env::var(claude::ISSUE_ENV).ok().and_then(|n| n.parse().ok()).filter(|_| o.pr.is_none() && cmd != "review-comments") {
        let path = claude::Subject::Issue(n).path()?;
        if cmd == "review-info" {
            println!("file: {}    (the issue's: your triage of it, and your talk with the user about it)", path.display());
            println!("issue: #{n}    (`gh issue view {n} --comments`; it has no code of its own: no base, no head, no diff)");
            println!("exists: {}", path.exists());
            let notes = claude::notes_path()?;
            println!("notes: {}    (your notes on this repo, kept across reviews; exists: {})", notes.display(), notes.exists());
            print_linked(claude::Subject::Issue(n));
            return Ok(());
        }
        return check_review(&path, &[]);
    }
    // The PR dv ran Claude on (`claude::PR_ENV`), while this checkout is still on it, or the one
    // named: as dv last fetched it and its threads, if lately (not GitHub again for each of a
    // review's many checks), else from GitHub.
    let dv_pr = std::env::var(claude::PR_ENV).ok().and_then(|n| n.parse().ok());
    let cached = o.pr.or(dv_pr).and_then(view::recent_github).filter(|(p, _)| o.pr.is_some() || on_pr(p));
    let (pr, threads) = match cached {
        Some((p, t)) => (Some(p), Some(t)),
        None => (gh::pr(o.pr).ok(), None),
    };
    if cmd == "review-comments" {
        // (This checkout's PR, found from it, or one named that it's on.)
        let ours = o.pr.is_none() || pr.as_ref().is_some_and(on_pr);
        return review_comments(pr.as_ref(), threads, ours);
    }
    let path = claude::path(pr.as_ref().map(|p| p.number))?;
    let base = diff_base(o, pr.as_ref(), o.pr.is_some())?;
    if cmd == "review-info" {
        let head = diff::git(&["rev-parse", "HEAD"])?;
        println!("file: {}", path.display());
        println!("base: {base}    (`git diff {base}` is the diff dv shows: base → working tree)");
        println!("head: {}", head.trim());
        match &pr {
            Some(p) => println!("pr:   #{} {}", p.number, p.title),
            None => println!("pr:   none (a local review of this branch)"),
        }
        println!("exists: {}", path.exists());
        let notes = claude::notes_path()?;
        println!("notes: {}    (your notes on this repo, kept across reviews; exists: {})", notes.display(), notes.exists());
        if let Some(p) = &pr {
            println!("review comments: `dv review-comments` lists the PR's, on GitHub (to answer them)");
            print_linked(claude::Subject::Pr(p.number));
        }
        return Ok(());
    }
    check_review(&path, &diff::load(&base, None, 3)?)
}

/// What closing `s` would close with it (`gh::linked`: a PR's issues, an issue's PRs, open,
/// here): `review-info`'s `with:` lines, for its closing comment's `"closing_with"`.
fn print_linked(s: claude::Subject) {
    let kind = if matches!(s, claude::Subject::Pr(_)) { "issue" } else { "PR" };
    match gh::linked(s) {
        Ok(ns) => ns.iter().for_each(|m| println!("with: #{m} ({kind}: closing this closes it too)")),
        Err(e) => println!("with: unknown ({e:#})"),
    }
}

/// `dv review-check`: the review at `path` placed on `files` (none: an issue's), said.
fn check_review(path: &std::path::Path, files: &[diff::FileDiff]) -> anyhow::Result<()> {
    let r = claude::check(path, files)?;
    for (kind, msgs) in [("fixed", &r.notes), ("warning", &r.warnings), ("error", &r.errors)] {
        msgs.iter().for_each(|m| println!("{kind}: {m}"));
    }
    if !r.errors.is_empty() {
        anyhow::bail!("{} of {} comment(s) can't be placed", r.errors.len(), r.comments);
    }
    let notes = claude::notes_path().ok().and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default();
    let over = claude::notes_over(&notes);
    if let Some(w) = &over {
        println!("warning: {w}");
    }
    println!("ok: {} comment(s), {} warning(s)", r.comments, r.warnings.len() + over.is_some() as usize);
    Ok(())
}

/// `dv review-comments`: the PR's review threads on GitHub as JSON, for Claude to read (and
/// answer, with `"about": <id>` on a comment of its own). Read only.
fn review_comments(pr: Option<&gh::Pr>, threads: Option<serde_json::Value>, here: bool) -> anyhow::Result<()> {
    let p = pr.context("no PR here (dv review-comments -p N for PR N)")?;
    let review = gh::parse_threads(&threads.map_or_else(|| gh::threads_json(p.number), Ok)?);
    // Its lines as in this checkout (`here`: it's on the PR, -p or not; local edits, unpushed or
    // diverged commits move them), as the view shows them and `dv review-check` places Claude's
    // answers; another PR's, as GitHub has them. (Its head not fetched: as GitHub has them too.)
    let moves = here.then(|| diff::tracked_diff(&p.head_oid, None, 0, &[]).ok()).flatten().map(|f| diff::hunks_by_file(&f)).unwrap_or_default();
    let threads: Vec<serde_json::Value> = review
        .threads
        .iter()
        .map(|t| t.here(&moves))
        .map(|t| {
            serde_json::json!({
                "path": t.path, "line": t.line, "side": if t.left { "old" } else { "new" },
                // (Outdated: `line` is gone; where it was, in the commit it was made on.)
                "original_line": t.original_line.filter(|_| t.outdated),
                // A range's start (only a range's), and its side: GitHub's can start on the old.
                "start_line": t.range_start().map(|s| s.0),
                "start_side": t.range_start().map(|s| if s.1 { "old" } else { "new" }),
                "resolved": t.resolved, "outdated": t.outdated,
                "comments": t.comments.iter().map(|c| serde_json::json!({ "id": c.id, "author": c.author, "body": c.body })).collect::<Vec<_>>(),
            })
        })
        .collect();
    println!("{}", serde_json::to_string_pretty(&threads)?);
    Ok(())
}

/// Write the dv-review skill where Claude Code finds personal skills.
fn install_skill() -> anyhow::Result<()> {
    let p = claude::skill_path()?;
    std::fs::create_dir_all(p.parent().context("skill path")?)?;
    std::fs::write(&p, claude::skill_file())?;
    println!("installed {} (dv keeps it up to date from now on)", p.display());
    Ok(())
}

/// The local branch gh checks PR `p` out on: its own name, or, with no remote here for its repo
/// (a fork's), `<owner>/<branch>` when that's the default branch's.
fn gh_branch(p: &gh::Pr) -> String {
    match remote_for(p).is_none() && p.head_branch == diff::default_branch() {
        true => format!("{}/{}", p.head_owner, p.head_branch),
        false => p.head_branch.clone(),
    }
}

/// The remote here for PR `p`'s repo, if there's one.
fn remote_for(p: &gh::Pr) -> Option<String> {
    diff::git(&["remote"]).unwrap_or_default().lines().map(str::trim).find(|r| diff::remote_is(Path::new("."), r, &p.head_repo)).map(str::to_owned)
}

/// `branch` is named as PR `p`'s is checked out by gh: the PR's own name, or `<owner>/<branch>`
/// (a fork's from its default branch).
fn branch_named(branch: &str, p: &gh::Pr) -> bool {
    !p.head_branch.is_empty() && (branch == p.head_branch || branch == format!("{}/{}", p.head_owner, p.head_branch))
}

/// `branch` in checkout `dir` is PR `p`'s: named so, and not only a namesake (yours, a fork's
/// `master` and yours): it tracks the PR (its ref, or its branch in its repo, as gh or a push
/// with -u set it), or has the PR's head in it or what dv last checked out for it. Where it
/// pushes says nothing (a namesake pushes there too). The one test.
fn on_branch(dir: &Path, branch: &str, p: &gh::Pr) -> bool {
    let cfg = |k: &str| diff::git_config(dir, &format!("branch.{branch}.{k}"));
    let to_pr = |r: Option<String>| r.is_some_and(|r| diff::remote_is(dir, &r, &p.head_repo));
    let holds = |c: &str| !c.is_empty() && diff::git_in(dir, &["merge-base", "--is-ancestor", c, &format!("refs/heads/{branch}")]).is_ok();
    let merge = cfg("merge");
    let tracks_pr = merge.as_deref() == Some(format!("refs/pull/{}/head", p.number).as_str())
        || (to_pr(cfg("remote")) && merge.as_deref() == Some(format!("refs/heads/{}", p.head_branch).as_str()));
    branch_named(branch, p) && (tracks_pr || holds(&p.head_oid) || last_checkout(p.number).is_some_and(|c| holds(&c)))
}

/// This checkout is on PR `p`: its branch, or (detached) the PR's own worktree dv made, not
/// any detached checkout (another PR's, a scratch one, mid-rebase).
fn on_pr(p: &gh::Pr) -> bool {
    on_pr_n(p.number, Some(p))
}

/// `on_pr`, by PR `n` (as GitHub has it, `p`, if that's known: its branch's name).
fn on_pr_n(n: u64, p: Option<&gh::Pr>) -> bool {
    let branch = diff::git(&["branch", "--show-current"]).unwrap_or_default();
    match branch.trim() {
        "" => {
            let real = |d: &str| std::fs::canonicalize(d).ok();
            let top = diff::git(&["rev-parse", "--show-toplevel"]).ok().and_then(|t| real(t.trim()));
            worktree_dir(n).is_ok_and(|(_, d)| top.is_some() && top == real(&d.to_string_lossy()))
        }
        b => p.is_some_and(|p| on_branch(Path::new("."), b, p)),
    }
}

/// `gh pr checkout`, except when you're already on the PR's branch and it has commits that
/// aren't on the PR (unpushed work, or a local rebase): then it stays as it is, and the note
/// returned says so; with none (the PR force-pushed), it's moved to the PR. Never resets work
/// of yours unless `force`.
pub(crate) fn checkout_or_keep(n: u64, force: bool, detach: bool, own: Option<&str>) -> anyhow::Result<Option<String>> {
    // Not under Claude at work in this checkout (a run, a pane, but `own`'s, the asker's):
    // on the PR already (its branch, its own worktree), shown as it is; else not opened here.
    let p = gh::pr(Some(n)).ok();
    let top = diff::git(&["rev-parse", "--show-toplevel"]).map(|t| PathBuf::from(t.trim()));
    if let Some((top, w)) = top.ok().and_then(|t| Some((t.clone(), crate::claude::at_work_in(&t, own)?))) {
        anyhow::ensure!(on_pr_n(n, p.as_ref()), "Claude is {w} in {}: open #{n} once it's done, or in a worktree of its own (-w)", top.display());
        return Ok(Some(format!("Claude is {w} here: shown as it is, not updated to PR #{n}")));
    }
    // On the PR already (its branch, its own worktree) with work of yours (or Claude's) it
    // doesn't have: kept, -f or not, said; not checked out over. The one place it's decided.
    let was_on = on_pr_n(n, p.as_ref());
    let detached_here = diff::git(&["branch", "--show-current"]).is_ok_and(|b| b.trim().is_empty());
    if was_on && let Some(note) = local_work(n, Path::new(".")) {
        return Ok(Some(note));
    }
    // Detached elsewhere with commits on no branch (not the PR's own worktree): a checkout would
    // leave them behind, git only warning (which gh keeps to itself). Said, not done.
    if detached_here
        && !force
        && !was_on
        && diff::git(&["rev-list", "-1", "HEAD", "--not", "--exclude=HEAD", "--all"]).is_ok_and(|o| !o.trim().is_empty())
        && !checked_out_by_dv()
    {
        anyhow::bail!("HEAD has commits on no branch: put them on one first (`git switch -c <name>`), or `dv {n} -f` to leave them");
    }
    // A branch of yours named as gh would name the PR's, not the PR's: gh would take it over
    // (fast-forward it, or reset it with -f). Said, not done.
    if !detach
        && let Some(p) = &p
        && let b = gh_branch(p)
        && diff::git(&["rev-parse", "--verify", "-q", &format!("refs/heads/{b}")]).is_ok()
        && !on_branch(Path::new("."), &b, p)
    {
        let track = remote_for(p).map_or(String::new(), |r| format!("if it is the PR's, `git branch -u {r}/{} {b}`; else ", p.head_branch));
        anyhow::bail!("your branch {b} isn't PR #{n}'s as far as dv can tell, only named like it (it doesn't track the PR, nor hold its head): {track}rename it (`git branch -m {b} <name>`), or `dv {n} -w` to review the PR in a worktree of its own");
    }
    // Checked out as the PR has it: what dv put here (nothing here is work done since). Never
    // gh's --force: its reset --hard would take your uncommitted edits too. -f (its branch,
    // not yours to keep: you weren't on it) is dv's reset --keep instead, edits kept or refused.
    // (The PR's own worktree, detached with nothing of yours: on the PR, not on its branch. Not
    // with the PR unknown: the guard against a namesake couldn't run.)
    let reset = force && !detach && (detached_here || !was_on) && p.is_some();
    let Err(e) = gh::checkout(n, detach) else {
        if reset {
            let pr = fetch_pr(n, Path::new("."))?;
            diff::git(&["reset", "-q", "--keep", &pr]).map_err(|e| e.context(format!("resetting PR #{n}'s branch to its head (uncommitted edits in the way?)")))?;
            record_checkout_at(n, &pr);
        } else {
            record_checked_out(n);
        }
        return Ok(None);
    };
    let msg = format!("{e:#}");
    // Its branch gone (merged and deleted): its head as GitHub keeps it (refs/pull/N),
    // detached. (Uncommitted edits carried, or refused.)
    if msg.contains("couldn't find remote ref") {
        let pr = fetch_pr(n, Path::new("."))?;
        diff::git(&["checkout", "-q", "--detach", &pr])?;
        record_checkout_at(n, &pr);
        return Ok(Some(format!("#{n}'s branch is gone: shown detached at its head")));
    }
    // (gh merges --ff-only on a branch of a remote of yours; fetches into it, a fork's.)
    let diverged = ["Not possible to fast-forward", "Diverging branches", "non-fast-forward"].iter().any(|p| msg.contains(p));
    let here = diff::git(&["branch", "--show-current"]).unwrap_or_default().trim().to_owned();
    // On its branch, or (a fork's, which gh refused before switching onto it; a same-repo
    // PR's it switched onto first) its branch here: onto it, then with nothing of yours (the PR
    // force-pushed) moved to the PR, uncommitted edits kept (or refused, if they'd clash). What's
    // there decides, the one rule again, not gh's order of steps.
    let theirs = p.as_ref().filter(|_| diverged && !detach).map(|p| (gh_branch(p), p)).filter(|(b, p)| on_branch(Path::new("."), b, p)).map(|(b, _)| b);
    if let Some(b) = theirs {
        if b != here {
            diff::git(&["switch", "-q", &b]).map_err(|e| e.context(format!("switching onto {b}, PR #{n}'s branch here")))?;
        }
        if !reset && let Some(note) = local_work(n, Path::new(".")) {
            return Ok(Some(note));
        }
        let pr = fetch_pr(n, Path::new("."))?;
        diff::git(&["reset", "-q", "--keep", &pr]).map_err(|e| e.context(format!("moving {b} to PR #{n}'s head (uncommitted edits in the way?)")))?;
        record_checkout_at(n, &pr);
        return Ok(None);
    }
    match diverged && !force && !detach {
        true => Err(e.context(format!(
            "your local branch for PR #{n} has diverged from the PR (local commits, or the PR was force-pushed); \
             check it out to review it as is, or `dv {n} -f` to reset it to the PR (dropping its local commits)"
        ))),
        false => Err(e),
    }
}

/// Commits in checkout `dir` that are only there, PR `n`'s head being `pr` (here) on `base`:
/// on neither (none behind it, nor still at what dv last checked out for it, the PR
/// force-pushed since; a checkout left on the base's commits has none: not yours to push).
/// The one rule for what's yours in a PR's checkout.
pub(crate) fn only_here(dir: &Path, n: u64, pr: &str, base: Option<&str>) -> usize {
    let d = dir.to_string_lossy().into_owned();
    let git = |args: &[&str]| diff::git(&[&["-C", d.as_str()], args].concat());
    let head = git(&["rev-parse", "HEAD"]).unwrap_or_default().trim().to_owned();
    if head == pr || git(&["merge-base", "--is-ancestor", &head, pr]).is_ok() || last_checkout(n).as_deref() == Some(head.as_str()) {
        return 0;
    }
    let range = format!("{pr}..HEAD");
    // (A base not fetched here: left out, so more is counted, never less.)
    let base = base.filter(|b| !b.is_empty()).map(crate::diff::remote_branch).filter(|b| git(&["rev-parse", "--verify", "-q", &format!("{b}^{{commit}}")]).is_ok());
    let mut count = vec!["rev-list", "--count", &range];
    if let Some(b) = &base {
        count.extend(["--not", b]);
    }
    // (Can't tell: one, kept as work, not taken for none.)
    git(&count).ok().and_then(|c| c.trim().parse().ok()).unwrap_or(1)
}

/// Commits in `dir` that PR `n` doesn't have (yours, or Claude's: a commit, an amend, a rebase): a
/// note saying they're kept, else `None` (nothing here but what dv checked out, or older:
/// updating to the PR is safe). Updating never drops them, `-f` or not: dv records the commit
/// it last checked out (`checkouts/pr-N` in its directory), so a PR its author force-pushed
/// still updates, while work done here since stays until you push it or drop it yourself.
pub(crate) fn local_work(n: u64, dir: &Path) -> Option<String> {
    let d = dir.to_string_lossy().into_owned();
    let git = |args: &[&str]| diff::git(&[&["-C", d.as_str()], args].concat());
    git(&["rev-parse", "HEAD"]).ok()?; // (a checkout to look in)
    // (Can't tell, GitHub out of reach: kept as it is, not updated over what may be work.)
    let pr = match fetch_pr(n, dir) {
        Ok(pr) => pr,
        Err(e) => return Some(format!("couldn't fetch #{n} to see what's only here ({e:#}): kept as it is")),
    };
    let base = gh::pr(Some(n)).map(|p| p.base).ok();
    let ahead = only_here(dir, n, &pr, base.as_deref());
    if ahead == 0 {
        return None;
    }
    let (s, are, them) = if ahead == 1 { ("", "isn't", "it") } else { ("s", "aren't", "them") };
    Some(format!(
        "{ahead} commit{s} here {are} on PR #{n} (yours or Claude's): kept, not updated to the PR. \
         Space g pushes {them}; to drop {them} instead, `git reset --hard {}`",
        &pr[..pr.len().min(12)]
    ))
}

/// PR `n`'s head as GitHub has it now, fetched into checkout `dir`: its commit. (A ref of this
/// dv's own, not FETCH_HEAD nor one another dv's fetch of it shares: another fetch meanwhile
/// would be taken for it, or delete it under this one.)
pub(crate) fn fetch_pr(n: u64, dir: &Path) -> anyhow::Result<String> {
    let at = format!("refs/dv/{}/pull/{n}", std::process::id());
    diff::git_in(dir, &["fetch", "-q", "--no-write-fetch-head", &crate::diff::remote(), &format!("+refs/pull/{n}/head:{at}")])?;
    let pr = diff::git_in(dir, &["rev-parse", &at]).map(|s| s.trim().to_owned());
    _ = diff::git_in(dir, &["update-ref", "-d", &at]);
    pr
}

/// After a checkout of PR `n`: what dv put here recorded, the PR's head as GitHub has it now,
/// when HEAD holds it (commits of yours above it, gh's ff having nothing to do, stay yours).
/// Not (pushed again meanwhile; HEAD may hold work of yours over an older head): can't tell,
/// nothing recorded (an older record errs towards keeping). Never HEAD itself.
fn record_checked_out(n: u64) {
    if let Ok(pr) = fetch_pr(n, Path::new("."))
        && diff::git(&["merge-base", "--is-ancestor", &pr, "HEAD"]).is_ok()
    {
        record_checkout_at(n, &pr);
    }
}

fn checkout_record(n: u64) -> Option<PathBuf> {
    claude::dv_dir().ok().map(|d| d.join("checkouts").join(format!("pr-{n}")))
}

/// This dv's binary, to run another of: as it is now. Replaced while dv runs (an install),
/// Linux gives the old one's path with " (deleted)" on it, which isn't there to run: the new
/// one at its path then (else `dv` on PATH).
/// Whether process `pid` is running: there, and not one that's exited and waits for its parent
/// to collect it (a zombie, `kill -0` all the same: a Claude run of a view since closed, under
/// `dv list`).
pub(crate) fn alive(pid: u32) -> bool {
    // Linux: its state in /proc, read (no process started: callers ask often); else `ps`.
    if let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        return stat.rsplit_once(") ").is_some_and(|(_, rest)| !rest.starts_with('Z'));
    }
    if std::path::Path::new("/proc/self/stat").exists() {
        return false; // (Linux, and it isn't there)
    }
    let out = std::process::Command::new("ps").args(["-o", "stat=", "-p", &pid.to_string()]).stderr(std::process::Stdio::null()).output();
    out.is_ok_and(|o| o.status.success() && o.stdout.first().is_some_and(|&s| s != b'Z'))
}

#[test]
fn a_zombie_isnt_alive() {
    assert!(alive(std::process::id()));
    // Exited, not waited for yet: a zombie.
    let mut child = std::process::Command::new("true").spawn().unwrap();
    let pid = child.id();
    std::thread::sleep(std::time::Duration::from_millis(200));
    assert!(!alive(pid));
    _ = child.wait();
    assert!(!alive(pid));
}

pub(crate) fn self_exe() -> PathBuf {
    std::env::current_exe().map_or_else(|_| PathBuf::from("dv"), runnable)
}

/// `p` (this binary's path, as Linux gives it) as one there is to run.
fn runnable(p: PathBuf) -> PathBuf {
    if p.exists() {
        return p;
    }
    p.to_str().and_then(|s| s.strip_suffix(" (deleted)")).map(PathBuf::from).filter(|p| p.exists()).unwrap_or_else(|| PathBuf::from("dv"))
}

/// HEAD is what dv last checked out for some PR (one whose branch is gone, detached at its
/// head, say): the PR's commits, not yours left on no branch. As `only_here` has it.
fn checked_out_by_dv() -> bool {
    let Ok(head) = diff::git(&["rev-parse", "HEAD"]) else { return false };
    let Some(dir) = checkout_record(0).and_then(|p| p.parent().map(Path::to_path_buf)) else { return false };
    std::fs::read_dir(dir).into_iter().flatten().flatten().any(|e| std::fs::read_to_string(e.path()).is_ok_and(|t| t.trim() == head.trim()))
}

/// The commit dv last checked PR `n` out at, here or in its worktree.
pub(crate) fn last_checkout(n: u64) -> Option<String> {
    Some(std::fs::read_to_string(checkout_record(n)?).ok()?.trim().to_owned())
}

/// Note what PR `n` is checked out at now (checked out, or pushed: GitHub has it), for
/// `only_here` next time.
fn record_checkout(n: u64) {
    if let Ok(head) = diff::git(&["rev-parse", "HEAD"]) {
        record_checkout_at(n, head.trim());
    }
}

/// `record_checkout`, at `sha`.
pub(crate) fn record_checkout_at(n: u64, sha: &str) {
    let Some(p) = checkout_record(n) else { return };
    _ = std::fs::create_dir_all(p.parent().unwrap_or(&p));
    _ = std::fs::write(p, sha);
}

/// Already at PR `p`'s head as `gh pr checkout` would leave it (`detach`ed, or on its branch),
/// so there's nothing to fetch.
fn at_head(p: &gh::Pr, detach: bool) -> bool {
    let head = diff::git(&["rev-parse", "HEAD"]).unwrap_or_default();
    let here = diff::git(&["branch", "--show-current"]).unwrap_or_default();
    let here = here.trim();
    let on_it = match detach {
        true => here.is_empty(),
        false => !here.is_empty() && on_branch(Path::new("."), here, p),
    };
    !p.head_oid.is_empty() && head.trim() == p.head_oid && on_it
}

/// Check PR `n` out in `<repo>-<n>` next to the repo (creating the worktree if needed) and make
/// it the current dir: detached at the PR head, or with `branch`, on the PR's branch (as
/// `gh pr checkout` sets it up, so pushing updates the PR). Refuses a dir that isn't a worktree
/// of this repo; git refuses to update one with local changes.
fn enter_worktree(n: u64, branch: bool, force: bool, known: Option<&gh::Pr>) -> anyhow::Result<(PathBuf, Option<String>)> {
    // Its one checkout (`pr_checkout`: a published replacement's worktree, on its branch, never
    // detached); or its branch checked out in one of yours already, on -b: there (git won't
    // check one branch out twice). Either brought up to the PR as its own would be.
    let (_, mine) = worktree_dir(n)?;
    let own = pr_checkout(n)?;
    let other = known.filter(|_| branch && own == mine).and_then(worktree_on_branch).filter(|d| *d != own);
    let branch = branch || own != mine || other.is_some();
    let there = other.as_ref().zip(known).map(|(o, p)| format!("#{n}'s branch {} is checked out in {}: opened there", p.head_branch, o.display()));
    let dir = other.unwrap_or(own);
    let existed = dir.exists();
    // Made just now at the PR's head: nothing in it is work. (A replacement's made again holds
    // its branch, with whatever's on it: as one that was there.)
    let remade = published_as(n).filter(|_| !existed && dir != mine);
    let fresh = !existed && remade.is_none();
    if existed {
        ensure_ours(&dir)?;
    } else if let Some(r) = remade {
        // A published replacement's, gone: made again as a replacement's is, on its branch.
        replace::worktree(&r, &worktree_dir(n)?.0)?;
    } else {
        // At the PR's head from the start: one left behind half set up (gh failed, dv was
        // killed) is then just behind the PR, never someone else's commits taken for work here.
        progress(Some(&format!("creating the worktree {}", dir.display())));
        let at = fetch_pr(n, Path::new("."))?; // (its HEAD keeps the commit)
        diff::git(&["worktree", "add", "--detach", &dir.to_string_lossy(), &at])?;
    }
    std::env::set_current_dir(&dir)?;
    if fresh {
        record_checkout(n); // what dv put here: nothing here is work done since
    }
    let note = if known.is_some_and(|p| at_head(p, !branch)) {
        record_checkout(n);
        None
    } else {
        progress(Some(&format!("checking out PR #{n} in {}", dir.display())));
        checkout_or_keep(n, force, !branch, None).map_err(|e| {
        // git words this a few ways depending on the step that hits it.
        let msg = format!("{e:#}");
        let in_use = ["already checked out", "already used by worktree", "checked out at"].iter().any(|p| msg.contains(p));
        let hint = match in_use {
            true => "\nthat branch is checked out in another worktree: drop -b, or switch that checkout to another branch",
            false => "",
        };
            e.context(format!("checking out PR #{n} in {}{hint}", dir.display()))
        })?
    };
    // (Where it opened, if not its own, with whatever else there is to say.)
    Ok((dir, [there, note].into_iter().flatten().reduce(|a, b| format!("{a}; {b}"))))
}

/// PR `n`'s one checkout dv works on it in: a published replacement's worktree (it's that
/// draft's PR: its branch is there), else its own `<repo>-N` (made or not, either). By dv's
/// records, not its branch's name (no GitHub lookup; never another PR's worktree).
pub(crate) fn pr_checkout(n: u64) -> anyhow::Result<PathBuf> {
    pr_worktrees(); // (git's own list as it is: one deleted by hand let go)
    let (main, own) = worktree_dir(n)?;
    Ok(published_as(n).and_then(|r| worktree_dir_named(&main, &replace::name(r.id)).ok()).unwrap_or(own))
}

/// The replacement published as PR `n`, if one was.
fn published_as(n: u64) -> Option<replace::Record> {
    replace::all().into_iter().find(|r| r.published == Some(n))
}

/// The main checkout's root (found from inside a worktree too) and PR `n`'s worktree next to it.
pub(crate) fn worktree_dir(n: u64) -> anyhow::Result<(PathBuf, PathBuf)> {
    let main = main_checkout(Path::new("."))?;
    Ok((main, worktree_dir_named(Path::new("."), &n.to_string())?))
}

/// The main checkout of the repo `d` is in (from inside a worktree too).
fn main_checkout(d: &Path) -> anyhow::Result<PathBuf> {
    let common = PathBuf::from(common_dir(d)?);
    Ok(match common.file_name().is_some_and(|f| f == ".git") {
        true => common.parent().context("no repo dir")?.to_owned(),
        false => PathBuf::from(diff::git(&["-C", &d.to_string_lossy(), "rev-parse", "--show-toplevel"])?.trim()),
    })
}

/// A worktree's dir next to the main checkout of the repo `d` is in: `<repo>-<suffix>`.
pub(crate) fn worktree_dir_named(d: &Path, suffix: &str) -> anyhow::Result<PathBuf> {
    let main = main_checkout(d)?;
    let name = main.file_name().context("repo has no dir name")?.to_string_lossy().into_owned();
    Ok(main.parent().context("repo has no parent dir")?.join(format!("{name}-{suffix}")))
}

/// Only ever touch a dir that's a worktree of the repo `root` is in.
pub(crate) fn ensure_worktree_of(dir: &Path, root: &Path) -> anyhow::Result<()> {
    if common_dir(dir).ok() != Some(common_dir(root)?) {
        anyhow::bail!("{} exists and isn't a worktree of this repo", dir.display());
    }
    Ok(())
}

/// PR worktrees of this repo (`<repo>-<n>` next to it, as `-w` makes them): (PR, dir, branch,
/// or `None` when detached).
pub(crate) fn pr_worktrees() -> Vec<(u64, PathBuf, Option<String>)> {
    let Ok((main, _)) = worktree_dir(0) else { return vec![] };
    let (Some(parent), Some(name)) = (main.parent(), main.file_name().map(|n| n.to_string_lossy().into_owned())) else { return vec![] };
    let list = diff::git(&["worktree", "list", "--porcelain"]).unwrap_or_default();
    let mut out = vec![];
    // Blocks of "worktree <path>", "HEAD <sha>", then "branch refs/heads/<b>" or "detached".
    for block in list.split("\n\n") {
        let field = |k: &str| block.lines().find_map(|l| l.strip_prefix(k));
        let Some(path) = field("worktree ").map(PathBuf::from) else { continue };
        // (One whose directory was deleted, not removed: let go, its branch with it.)
        if field("prunable").is_some() {
            _ = diff::git(&["worktree", "prune"]);
            continue;
        }
        let n = path.file_name().and_then(|f| f.to_str()?.strip_prefix(&format!("{name}-"))?.parse().ok());
        if let (Some(n), true) = (n, path.parent() == Some(parent)) {
            out.push((n, path, field("branch refs/heads/").map(str::to_owned)));
        }
    }
    out
}

/// Whether `dir` is one of dv's own worktrees of the repo checked out at `main`, as it names
/// them next to it: a PR's (`<repo>-<n>`), a replacement's or new PR's (`replace::name`).
fn dv_worktree(main: &Path, dir: &Path) -> bool {
    let (Some(name), Some(f)) = (main.file_name(), dir.file_name()) else { return false };
    let Some(suffix) = f.to_string_lossy().strip_prefix(&format!("{}-", name.to_string_lossy())).map(str::to_owned) else { return false };
    let id = suffix.strip_prefix("replace-").or_else(|| suffix.strip_prefix("new-")).unwrap_or(&suffix);
    dir.parent() == main.parent() && id.parse::<u64>().is_ok()
}

#[test]
fn dv_worktrees_by_name() {
    let main = Path::new("/r/diffview");
    for (d, dvs) in [("/r/diffview-12", true), ("/r/diffview-replace-3", true), ("/r/diffview-new-1", true), ("/r/diffview-feature", false), ("/s/diffview-12", false), ("/r/diffview", false)] {
        assert_eq!(dv_worktree(main, Path::new(d)), dvs, "{d}");
    }
}

pub(crate) fn common_dir(d: &Path) -> anyhow::Result<String> {
    Ok(diff::git(&["-C", &d.to_string_lossy(), "rev-parse", "--path-format=absolute", "--git-common-dir"])?.trim().to_owned())
}

/// `dv scratch <rev>`: for Claude, a checkout of its own at `rev` (detached, in dv's directory,
/// where it may write), to find out rather than ask: whether a test fails without the fix,
/// whether the base builds. Ones over a day old go first; `dv scratch --rm <dir>` removes one
/// now. What to tell Claude.
fn scratch(rest: &[String]) -> anyhow::Result<String> {
    let root = claude::scratch_dir()?.canonicalize()?;
    // (git's record of it too: pruned only if git couldn't remove it, not the user's others.)
    let remove = |d: &std::path::Path| {
        let failed = diff::git(&["worktree", "remove", "--force", &d.to_string_lossy()]).is_err();
        _ = std::fs::remove_dir_all(d);
        if failed {
            _ = diff::git(&["worktree", "prune"]);
        }
    };
    if rest.first().map(String::as_str) == Some("--rm") {
        let given = rest.get(1).context("dv scratch --rm <dir>")?;
        let d = PathBuf::from(given).canonicalize().with_context(|| format!("no {given}"))?;
        anyhow::ensure!(is_scratch(&root, &d), "{} isn't one of dv's scratch checkouts", d.display());
        remove(&d);
        return Ok(format!("removed {}", d.display()));
    }
    let rev = rest.first().filter(|r| !r.starts_with('-')).context("dv scratch <rev>, e.g. `dv scratch HEAD` or `dv scratch origin/master`")?;
    let day = std::time::Duration::from_secs(24 * 60 * 60);
    for e in std::fs::read_dir(&root).into_iter().flatten().flatten() {
        if e.metadata().and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|a| a > day)) {
            remove(&e.path());
        }
    }
    let sha = diff::git(&["rev-parse", "--short", "--verify", "--end-of-options", &format!("{rev}^{{commit}}")])?.trim().to_owned();
    let dir = root.join(format!("{sha}-{}", std::process::id()));
    let d = dir.display();
    diff::git(&["worktree", "add", "--detach", "--quiet", &dir.to_string_lossy(), &sha])?;
    Ok(format!(
        "{d}\n(a checkout of {rev} at {sha}, detached and yours: edit its files, then build and test it with \
         `dv cargo test --manifest-path {d}/Cargo.toml` (or any `dv cargo` command, its subcommand first, with --manifest-path; it \
         builds from nothing, and takes the toolchain and cargo config of where you are, not its own); removed \
         after a day, or now with `dv scratch --rm {d}`)"
    ))
}

/// Whether `d` is one of the scratch checkouts in `root` (itself: not a directory in one).
fn is_scratch(root: &std::path::Path, d: &std::path::Path) -> bool {
    d.parent() == Some(root)
}

/// `dv cargo [+toolchain] <check|build|test|clippy|doc|bench|fmt --check> …`: for Claude, cargo
/// on any toolchain (as CI pins one), as a permission rule can't name every version; only what
/// checks or measures the code, nothing that changes or publishes it; out of benchmarks' way,
/// or a benchmark with the machine to itself (`bench`). Its exit code.
fn checked_cargo(args: &[String]) -> anyhow::Result<i32> {
    let sub = args.iter().find(|a| !a.starts_with(['+', '-'])).map(String::as_str).unwrap_or(""); // (past `-q` and the like)
    let fmt_check = sub == "fmt" && args.iter().any(|a| a == "--check");
    anyhow::ensure!(
        ["check", "build", "test", "clippy", "doc", "bench"].contains(&sub) || fmt_check,
        "dv cargo runs check, build, test, clippy, doc, bench or fmt --check (on any +toolchain), not `{sub}`"
    );
    // A benchmark with the machine to itself (others' builds waited for, held off); a build
    // once none has it (`bench`). Cargo holds the lock (its stdin): as long as it runs.
    let held = match sub {
        "bench" => bench::bench(&format!("cargo {}", args.join(" ")))?,
        _ => bench::build()?,
    };
    let mut cargo = std::process::Command::new("cargo");
    if let Some(h) = &held {
        cargo.stdin(h.stdin());
    }
    Ok(cargo.args(args).status()?.code().unwrap_or(1))
}

/// The worktree of this repo that has PR `p`'s branch checked out, if one does and it's the
/// PR's (not just a branch of the same name, a fork's `master`, say): it pushes to the PR's
/// branch (behind it, diverged: a rebase there, an amend), or its history holds the PR's head.
fn worktree_on_branch(p: &gh::Pr) -> Option<PathBuf> {
    let list = diff::git(&["worktree", "list", "--porcelain"]).ok()?;
    // (Either name gh gives it; a namesake's not it: `on_branch`.)
    [p.head_branch.clone(), format!("{}/{}", p.head_owner, p.head_branch)]
        .into_iter()
        .find_map(|b| checked_out_at(&list, &b).filter(|dir| on_branch(dir, &b, p)))
}

/// From `git worktree list --porcelain`: the worktree with `branch` checked out.
fn checked_out_at(list: &str, branch: &str) -> Option<PathBuf> {
    let want = format!("branch refs/heads/{branch}");
    list.split("\n\n").find(|w| w.lines().any(|l| l == want)).and_then(|w| w.lines().find_map(|l| l.strip_prefix("worktree "))).map(PathBuf::from)
}

fn ensure_ours(dir: &Path) -> anyhow::Result<()> {
    ensure_worktree_of(dir, Path::new("."))
}

/// `dv 123 --rm` (and `D D` in `dv list`): remove PR 123's worktree, saying what was done. git
/// refuses if it has local changes (`force` discards them). A branch checked out there is
/// kept, since it may have unpushed commits.
pub(crate) fn remove_worktree(n: u64, force: bool) -> anyhow::Result<String> {
    let (main, dir) = worktree_dir(n)?;
    if !dir.exists() {
        pr_worktrees(); // (one deleted, not removed: let go)
        anyhow::bail!("no worktree at {}", dir.display());
    }
    ensure_ours(&dir)?;
    // Not under Claude at work there (a run, a pane: on it, or in it on any key): its claim,
    // held while removing, as a draft's removal holds its own.
    let _claim = crate::claude::claim(&crate::claude::pr_key(n), "removing its worktree", None)?.map_err(|w| anyhow::anyhow!("Claude is {w} on #{n}: remove it once it's done"))?;
    if let Some(w) = crate::claude::at_work_in(&dir, None) {
        anyhow::bail!("Claude is {w} in {}: remove it once it's done", dir.display());
    }
    let branch = diff::git(&["-C", &dir.to_string_lossy(), "branch", "--show-current"]).unwrap_or_default();
    // Detached, its commits beyond the PR are on no branch: removed with it, lost. (On a
    // branch, they stay on it.)
    if !force && branch.trim().is_empty() {
        crate::merge::nothing_to_lose(&dir, n)?;
    }
    // (Not from inside the dir being removed; else where it was, a list's home kept.)
    if std::env::current_dir().is_ok_and(|c| c.starts_with(&dir)) {
        std::env::set_current_dir(&main)?;
    }
    let (d, m) = (dir.to_string_lossy(), main.to_string_lossy());
    let mut args = vec!["-C", &m, "worktree", "remove"];
    if force {
        args.push("--force");
    }
    args.push(&d);
    diff::git(&args).map_err(|e| match format!("{e:#}").contains("modified or untracked") {
        true => e.context(format!("{} has local changes; `dv {n} --rm -f` discards them", dir.display())),
        false => e,
    })?;
    Ok(match Some(branch.trim()).filter(|b| !b.is_empty()) {
        Some(b) => format!("removed {}; kept branch {b} (`git branch -D {b}` deletes it, if nothing on it is unpushed)", dir.display()),
        None => format!("removed {}", dir.display()),
    })
}

#[test]
fn scratch_rm_only_a_checkout() {
    let root = std::path::Path::new("/d/scratch");
    assert!(is_scratch(root, &root.join("abc-1")));
    assert!(!is_scratch(root, root)); // all of them
    assert!(!is_scratch(root, &root.join("abc-1/src"))); // in one
    assert!(!is_scratch(root, std::path::Path::new("/tmp")));
}

#[test]
fn args() {
    let p = |s: &str| parse_args(s.split_whitespace().map(str::to_owned));
    let pr = |n, w, b, f| Opts { pr: Some(n), worktree: w, branch: b, force: f, ..Opts::default() };
    assert_eq!(p("2258 -wb").unwrap(), pr(2258, true, true, false));
    assert_eq!(p("-wbf 2258").unwrap(), pr(2258, true, true, true));
    assert_eq!(p("--pr 2258 -w -b").unwrap(), pr(2258, true, true, false));
    assert_eq!(p("--pr=2258 --worktree").unwrap(), pr(2258, true, false, false));
    assert_eq!(p("-p 7").unwrap(), pr(7, false, false, false));
    assert_eq!(p("main").unwrap(), Opts { base: Some("main".into()), ..Opts::default() });
    assert!(p("-wx").is_err());
    assert_eq!(p("2258 --rm -f").unwrap(), Opts { pr: Some(2258), rm: true, force: true, ..Opts::default() });
    let l = p("list -wbf").unwrap();
    assert!(l.list && l.pr.is_none());
    assert_eq!(l.flags(), "-wbf");
    assert_eq!(p("list").unwrap().flags(), "");
    assert_eq!(p("review-info -p 7").unwrap(), Opts { pr: Some(7), cmd: Some("review-info"), ..Opts::default() });
    for v in ["version", "--version", "-V"] {
        assert_eq!(p(v).unwrap(), Opts { cmd: Some("version"), ..Opts::default() });
    }
    assert_eq!(p("review-check").unwrap().cmd, Some("review-check"));
    let a = p("amend abc1234 src/a.rs 12").unwrap();
    assert_eq!((a.cmd, a.rest, a.pr, a.base), (Some("amend"), vec!["abc1234".into(), "src/a.rs".into(), "12".into()], None, None));
    let r = p("replace 12 15").unwrap();
    assert_eq!((r.cmd, r.pr, r.more), (Some("replace"), Some(12), vec![15]));
    // What doesn't go together, said at once; only --pr takes a value.
    for bad in ["5 -b", "review-info -b", "5 6", "list 5", "--no-mouse=1", "-w", "list --rm"] {
        assert!(p(bad).is_err(), "{bad}");
    }
    assert_eq!(p("-p12").unwrap(), pr(12, false, false, false));
    assert_eq!(p("#12").unwrap(), pr(12, false, false, false));
    assert_eq!(p("--pr=#12").unwrap(), pr(12, false, false, false));
    assert!(p("5 -p 6").is_err());
    assert!(p("prepare-worktree 5 -b").is_ok());
}

#[test]
fn branch_checked_out_elsewhere() {
    let list = "worktree /r/bdk\nHEAD 1111\nbranch refs/heads/master\n\nworktree /r/bdk-2390\nHEAD 2222\ndetached\n\nworktree /r/bdk-replace-2345\nHEAD 8e81\nbranch refs/heads/dv/replace-2345\n";
    assert_eq!(checked_out_at(list, "dv/replace-2345"), Some(PathBuf::from("/r/bdk-replace-2345")));
    assert_eq!(checked_out_at(list, "dv/replace"), None); // the whole name, not a prefix
    assert_eq!(checked_out_at(list, "fix"), None);
}

#[test]
fn self_exe_after_an_install() {
    // As a running dv sees itself: here, the test binary, which is there.
    assert!(self_exe().exists());
    // Replaced by an install meanwhile: the path Linux gives isn't there; the new one at it is.
    let dir = std::env::temp_dir().join(format!("dv-self-exe-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let bin = dir.join("dv");
    std::fs::write(&bin, "").unwrap();
    assert_eq!(runnable(dir.join("dv (deleted)")), bin);
    assert_eq!(runnable(dir.join("gone (deleted)")), PathBuf::from("dv")); // nothing there: PATH's
    _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_prs_branch_as_gh_names_it() {
    let p = gh::Pr { head_branch: "fix".into(), head_owner: "amy".into(), ..Default::default() };
    assert!(branch_named("fix", &p) && branch_named("amy/fix", &p) && !branch_named("amy-fix", &p));
    assert!(!branch_named("main", &p) && !branch_named("fix", &gh::Pr::default()));
}
