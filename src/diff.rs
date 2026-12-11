//! Run `git diff` and parse its unified output.
use anyhow::{bail, Context, Result};
use std::process::Command;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    File,
    Hunk,
    Ctx,
    Add,
    Del,
    /// View-only rows (never parsed from git): a review comment's author line and body line.
    Thread,
    Comment,
}

impl Kind {
    /// A line of the diff's code (unchanged, added or removed): not a header, a hunk, a comment.
    pub fn is_code(self) -> bool {
        matches!(self, Kind::Ctx | Kind::Add | Kind::Del)
    }
}

#[derive(Clone, Debug)]
pub struct Line {
    pub kind: Kind,
    pub old: Option<u32>,
    pub new: Option<u32>,
    pub text: String,
}

#[derive(Debug)]
pub struct FileDiff {
    pub path: String,
    pub old_path: String,
    pub meta: String,
    /// What's shown: hunk headers and lines (`shown` over `full`).
    pub lines: Vec<Line>,
    /// Every line of the file's diff (whole-file context), without hunk headers.
    pub full: Vec<Line>,
    /// Git's hunk headers at default context: (new start, function-context suffix).
    pub headers: Vec<(u32, String)>,
}

impl FileDiff {
    /// Split parsed output into `full` lines and `headers`.
    fn prepare(&mut self) {
        self.headers = self.lines.iter().filter(|l| l.kind == Kind::Hunk).filter_map(|l| header(&l.text)).collect();
        self.full = self.lines.iter().filter(|l| l.kind != Kind::Hunk).cloned().collect();
    }
}

/// A shown hunk header: (new start, new count, function context).
pub fn hunk_label(h: &str) -> Option<(u32, u32, String)> {
    let new = h.split_whitespace().nth(2)?.get(1..)?;
    let (start, count) = new.split_once(',').unwrap_or((new, "1"));
    Some((start.parse().ok()?, count.parse().ok()?, h.splitn(3, "@@").nth(2).unwrap_or("").trim().to_owned()))
}

/// Char ranges within a line.
pub type Spans = Vec<(usize, usize)>;

/// Which items of `a` and of `b` are in their longest common subsequence (`same`), in order:
/// the kept ones pair up. O(n·m): callers cap their input.
pub fn lcs<T>(a: &[T], b: &[T], same: impl Fn(&T, &T) -> bool) -> (Vec<bool>, Vec<bool>) {
    let (n, m) = (a.len(), b.len());
    let mut dp = vec![vec![0u32; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            dp[i][j] = if same(&a[i], &b[j]) { dp[i + 1][j + 1] + 1 } else { dp[i + 1][j].max(dp[i][j + 1]) };
        }
    }
    let (mut ka, mut kb) = (vec![false; n], vec![false; m]);
    let (mut i, mut j) = (0, 0);
    while i < n && j < m {
        if same(&a[i], &b[j]) {
            (ka[i], kb[j]) = (true, true);
            (i, j) = (i + 1, j + 1);
        } else if dp[i + 1][j] >= dp[i][j + 1] {
            i += 1;
        } else {
            j += 1;
        }
    }
    (ka, kb)
}

/// Changed spans between a removed line and the added line it pairs with, as char ranges in
/// each. `None` when they're too different for word-level highlighting to help.
pub fn word_diff(a: &str, b: &str) -> Option<(Spans, Spans)> {
    let (ac, bc): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let (at, bt) = (tokens(&ac), tokens(&bc));
    if at.len() * bt.len() > 250_000 {
        return None; // ponytail: quadratic LCS; skip very long lines.
    }
    let same = |x: &(usize, usize), y: &(usize, usize)| tok(&ac, *x) == tok(&bc, *y);
    let (ka, kb) = lcs(&at, &bt, same);
    // Too little in common: the whole line changed, so word emphasis would just be noise.
    let solid = |c: &[char], t: &[(usize, usize)], keep: &[bool], kept: bool| -> usize {
        t.iter().zip(keep).filter(|(_, k)| **k == kept).map(|(t, _)| c[t.0..t.1].iter().filter(|c| !c.is_whitespace()).count()).sum()
    };
    let same = solid(&ac, &at, &ka, true) + solid(&bc, &bt, &kb, true);
    let diff = solid(&ac, &at, &ka, false) + solid(&bc, &bt, &kb, false);
    if same == 0 || diff == 0 || same < diff {
        return None;
    }
    Some((spans(&ac, &at, &ka), spans(&bc, &bt, &kb)))
}

fn tok(c: &[char], t: (usize, usize)) -> &[char] {
    &c[t.0..t.1]
}

/// Word runs, whitespace runs, and single punctuation chars, as char ranges.
fn tokens(c: &[char]) -> Vec<(usize, usize)> {
    let class = |c: char| if c.is_alphanumeric() || c == '_' { 0 } else if c.is_whitespace() { 1 } else { 2 };
    let mut out = vec![];
    let mut i = 0;
    while i < c.len() {
        let k = class(c[i]);
        let mut j = i + 1;
        while k != 2 && j < c.len() && class(c[j]) == k {
            j += 1;
        }
        out.push((i, j));
        i = j;
    }
    out
}

/// Unmatched tokens as merged char ranges (whitespace between two changes joins them).
fn spans(c: &[char], t: &[(usize, usize)], keep: &[bool]) -> Vec<(usize, usize)> {
    let mut out: Vec<(usize, usize)> = vec![];
    for (k, &(s, e)) in t.iter().enumerate() {
        let ws = c[s..e].iter().all(|c| c.is_whitespace());
        let changed = !keep[k] || (ws && k > 0 && !keep[k - 1] && t.get(k + 1).is_some() && !keep[k + 1]);
        if !changed {
            continue;
        }
        match out.last_mut() {
            Some(last) if last.1 == s => last.1 = e,
            _ => out.push((s, e)),
        }
    }
    out
}

fn header(h: &str) -> Option<(u32, String)> {
    let new = h.split_whitespace().nth(2)?.get(1..)?.split(',').next()?.parse().ok()?;
    Some((new, h.splitn(3, "@@").nth(2).unwrap_or("").to_owned()))
}

/// Load the diff with whole-file context (so any hunk can be expanded without asking git
/// again), plus git's function-context hunk headers from a normal `ctx`-line diff.
/// `to`: a commit to diff up to, else the working tree.
pub fn load(base: &str, to: Option<&str>, ctx: u32) -> Result<Vec<FileDiff>> {
    let mut files = diff(base, to, 1_000_000, &[])?;
    // (Only for its headers: untracked files have no function context, so not them again.)
    let mut normal = tracked_diff(base, to, ctx, &[])?;
    for f in &mut files {
        if let Some(g) = normal.iter_mut().find(|g| g.path == f.path) {
            f.headers = std::mem::take(&mut g.headers);
        }
    }
    Ok(files)
}

/// Hunks over `full`: (first, last) changed-line index, grouped like git (changes at most
/// 2·ctx lines apart share a hunk). A hunk is identified by its first index.
pub fn hunks(full: &[Line], ctx: usize) -> Vec<(usize, usize)> {
    let mut out: Vec<(usize, usize)> = vec![];
    for i in (0..full.len()).filter(|&i| matches!(full[i].kind, Kind::Add | Kind::Del)) {
        match out.last_mut() {
            Some((_, last)) if i - *last - 1 <= 2 * ctx => *last = i,
            _ => out.push((i, i)),
        }
    }
    out
}

/// Lines `lo..=hi` with `ctx` lines of context around, plus `extra` (fewer, negative), as a
/// span for `merge_windows`, for `key`.
pub fn widen<K>(lo: usize, hi: usize, ctx: usize, extra: i64, key: K) -> (usize, usize, K) {
    let x = (ctx as i64 + extra).max(0) as usize;
    (lo.saturating_sub(x), hi + x, key)
}

/// Spans of a file's whole diff (`len` lines: first, last, and what each's for), as the windows
/// shown: merged where they meet, each with what it covers (once, in order); `whole`, the
/// entire file, covering them all.
pub fn merge_windows<K: Ord>(mut spans: Vec<(usize, usize, K)>, len: usize, whole: bool) -> Vec<(usize, usize, Vec<K>)> {
    if len == 0 {
        return vec![];
    }
    spans.sort_by_key(|s| (s.0, s.1));
    let keys = |mut ks: Vec<K>| {
        ks.sort();
        ks.dedup();
        ks
    };
    if whole {
        return vec![(0, len - 1, keys(spans.into_iter().map(|s| s.2).collect()))];
    }
    let mut out: Vec<(usize, usize, Vec<K>)> = vec![];
    for (lo, hi, at) in spans {
        let hi = hi.min(len - 1);
        match out.last_mut() {
            Some(w) if lo <= w.1 + 1 => {
                w.1 = w.1.max(hi);
                w.2.push(at);
            }
            _ => out.push((lo, hi, vec![at])),
        }
    }
    out.into_iter().map(|(lo, hi, ks)| (lo, hi, keys(ks))).collect()
}

/// The lines to show for `windows`, each range under a `@@` header (with git's function context).
pub fn shown<K>(full: &[Line], windows: &[(usize, usize, K)], headers: &[(u32, String)]) -> Vec<Line> {
    let mut out = vec![];
    for (lo, hi, _) in windows {
        let part = &full[*lo..=*hi];
        let start = |f: fn(&Line) -> Option<u32>| part.iter().find_map(f).unwrap_or(0);
        let count = |f: fn(&Line) -> Option<u32>| part.iter().filter(|l| f(l).is_some()).count() as u32;
        let (os, oc, ns, nc) = (start(|l| l.old), count(|l| l.old), start(|l| l.new), count(|l| l.new));
        let suffix = headers.iter().find(|(n, _)| (ns..=ns + nc).contains(n)).map_or("", |h| h.1.as_str());
        let text = format!("@@ -{os},{oc} +{ns},{nc} @@{suffix}");
        out.push(Line { kind: Kind::Hunk, old: None, new: None, text });
        out.extend(part.iter().cloned());
    }
    out
}

/// Whether `remote` (a remote's name in the checkout at `dir`, or a URL, as `gh pr checkout`
/// sets one for a fork) pushes to GitHub repo `repo` (`owner/name`).
pub fn remote_is(dir: &std::path::Path, remote: &str, repo: &str) -> bool {
    let url = git_in(dir, &["remote", "get-url", "--push", remote]).map_or_else(|_| remote.to_owned(), |u| u.trim().to_owned());
    let url = url.trim_end_matches('/').trim_end_matches(".git").to_lowercase();
    !repo.is_empty() && url.strip_suffix(&repo.to_lowercase()).is_some_and(|r| r.ends_with(['/', ':']))
}

/// The remote branch `here` in the checkout at `dir` pushes to: its push remote, else the
/// default one, else its remote (a name, or a URL).
pub fn push_remote(dir: &std::path::Path, here: &str) -> Option<String> {
    git_config(dir, &format!("branch.{here}.pushRemote"))
        .or_else(|| git_config(dir, "remote.pushDefault"))
        .or_else(|| git_config(dir, &format!("branch.{here}.remote")))
}

/// Git config `key` in the checkout at `dir`, set and not empty.
pub fn git_config(dir: &std::path::Path, key: &str) -> Option<String> {
    git_in(dir, &["config", "--get", key]).ok().map(|v| v.trim().to_owned()).filter(|v| !v.is_empty())
}

/// Where branch `here` in the checkout at `dir` pushes to: its push remote (or its remote), and
/// the branch there: the PR's (`pr`: its branch and repo) when it tracks that, in that repo,
/// whatever it's called here; else its own name.
pub fn push_target(dir: &std::path::Path, here: &str, pr: Option<(&str, &str)>) -> Option<(String, String)> {
    let remote = push_remote(dir, here)?;
    // (Not the branch it tracks, unless that's the PR's: one started from `origin/main` tracks
    // `main`, but isn't it, whatever it's named.)
    let merge = git_config(dir, &format!("branch.{here}.merge")).map(|m| m.trim_start_matches("refs/heads/").to_owned());
    let theirs = |m: &String| pr.is_some_and(|(b, repo)| m == b && remote_is(dir, &remote, repo));
    let branch = merge.filter(theirs).unwrap_or_else(|| here.to_owned());
    Some((remote, branch))
}

/// `git -C dir …`.
pub fn git_in(dir: &std::path::Path, args: &[&str]) -> Result<String> {
    let d = dir.to_string_lossy();
    git(&[&["-C", d.as_ref()], args].concat())
}

/// dv holds the terminal (its view's up): git (dv's own, or gh's) mustn't ask anything there.
static HELD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn hold_terminal(on: bool) {
    HELD.store(on, std::sync::atomic::Ordering::SeqCst);
}

/// `cmd` (git, or gh, which runs git) asking for a passphrase or a password only where that's
/// yours to answer: dv's own thread, its view not up, a terminal to ask on (before the view, or
/// after: `dv N`'s checkout, a merge). Anywhere else (the view up, a background thread, a `dv
/// replace` of its own) it fails, and says why, rather than drawing a prompt over what's there
/// and waiting. ssh in batch mode, your `core.sshCommand` kept; `GIT_SSH_COMMAND` or
/// `GIT_SSH` of yours, left as it is.
pub fn no_prompt(cmd: &mut Command) -> &mut Command {
    static SSH: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    let may_ask = !HELD.load(std::sync::atomic::Ordering::SeqCst)
        && std::thread::current().name() == Some("main")
        && std::io::IsTerminal::is_terminal(&std::io::stdin());
    if may_ask {
        return cmd;
    }
    // Your ssh as git would pick it (`GIT_SSH_COMMAND`, `core.sshCommand`, ssh), in batch
    // mode. (`GIT_SSH`, a program, takes no options: left as it is.)
    // ponytail: read once, where dv first runs it; a per-worktree core.sshCommand would need it per call.
    let ssh = SSH.get_or_init(|| {
        let config = || Command::new("git").args(["config", "core.sshCommand"]).output().ok().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned());
        let own = std::env::var("GIT_SSH_COMMAND").ok().or_else(config).filter(|s| !s.is_empty());
        if own.is_none() && std::env::var_os("GIT_SSH").is_some() {
            return None;
        }
        // (Bounded: a connection half-open after a sleep fails in a minute, not hours.)
        Some(format!("{} -o BatchMode=yes -o ConnectTimeout=20 -o ServerAliveInterval=15 -o ServerAliveCountMax=2", own.as_deref().unwrap_or("ssh")))
    });
    if let Some(s) = ssh {
        cmd.env("GIT_SSH_COMMAND", s);
    }
    cmd.env("GIT_TERMINAL_PROMPT", "0").env("GIT_HTTP_LOW_SPEED_LIMIT", "1000").env("GIT_HTTP_LOW_SPEED_TIME", "30")
}

/// Why `cmd` (git's or gh's) failed when it's ssh that `no_prompt` kept from asking: first in
/// what it says, as git's "fatal:" doesn't say it.
pub fn unasked(cmd: &Command, err: &str) -> Option<&'static str> {
    if !cmd.get_envs().any(|(k, _)| k == "GIT_TERMINAL_PROMPT") {
        return None;
    }
    if err.contains("Host key verification failed") {
        Some("ssh isn't let ask whether to trust a new host over dv (do this from a terminal)")
    } else if err.contains("Permission denied (publickey") {
        Some("ssh isn't let ask for your passphrase over dv (ssh-add your key, or do this from a terminal)")
    } else {
        None
    }
}

pub fn git(args: &[&str]) -> Result<String> {
    // Never an editor (a rebase's, a commit's): dv holds the terminal. These beat git's config.
    // And no signature lines in `git log`'s output (`log.showSignature`): dv parses it. What
    // isn't committed (`git status`): each new file, as the diff lists them (`ls-files
    // --others`), whatever the config; a check of tracked files only says
    // `--untracked-files=no`. No prompt over the view (`no_prompt`).
    let mut cmd = Command::new("git");
    cmd.args(["-c", "log.showSignature=false", "-c", "status.showUntrackedFiles=all"]);
    let out = no_prompt(&mut cmd)
        .args(args)
        .env("GIT_EDITOR", "true")
        .env("GIT_SEQUENCE_EDITOR", "true")
        // dv's reads (`git status` every few seconds) never take the index lock from a commit
        // or rebase at work in the same checkout (Claude's `dv amend`, yours).
        .env("GIT_OPTIONAL_LOCKS", "0")
        .output()
        .context("running git")?;
    if !out.status.success() {
        // Why first, as a message shows its first line: a push's ref the remote refused, and
        // why (" ! [remote rejected] … (refusing … without `workflow` scope)"), before git's
        // "error: failed to push some refs"; git's "fatal:" / "error:" lines before what it was
        // doing ("Preparing worktree"). Then the command, last (long: it'd hide the why).
        let err = String::from_utf8_lossy(&out.stderr);
        let why: Vec<&str> = unasked(&cmd, &err).into_iter().chain(why_first(&err)).collect();
        bail!("{} (git {})", why.join("\n"), args.join(" "));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// git's stderr, its lines ordered why first: a ref the remote refused (and why), then
/// "fatal:" / "error:", then the rest (what it was doing).
fn why_first(err: &str) -> Vec<&str> {
    let mut lines: Vec<&str> = err.lines().map(str::trim_start).filter(|l| !l.is_empty()).collect();
    lines.sort_by_key(|l| match l {
        l if l.starts_with("! [") => 0,
        l if l.starts_with("fatal:") || l.starts_with("error:") => 1,
        _ => 2,
    });
    lines
}

#[test]
fn a_push_refused_says_why_first() {
    let err = "To https://github.com/me/r.git\n ! [remote rejected] b -> b (refusing to allow an OAuth App to create or update workflow `.github/workflows/ci.yml` without `workflow` scope)\nerror: failed to push some refs to 'https://github.com/me/r.git'\n";
    let why = why_first(err);
    assert!(why[0].starts_with("! [remote rejected]") && why[0].contains("`workflow` scope"), "{why:?}");
    assert!(why[1].starts_with("error: failed to push") && why[2].starts_with("To "));
}

/// GitHub's page for this repo (`https://github.com/owner/name`), from its remote's URL (SSH or
/// HTTPS): for `#123` links where there's no PR to say.
pub fn github_url() -> Option<String> {
    github_url_of(git(&["remote", "get-url", &remote()]).ok()?.trim())
}

fn github_url_of(remote: &str) -> Option<String> {
    let path = remote.split_once("github.com")?.1.trim_start_matches([':', '/']);
    let path = path.trim_end_matches('/').trim_end_matches(".git");
    path.split_once('/').filter(|(o, r)| !o.is_empty() && !r.is_empty() && !r.contains('/')).map(|_| format!("https://github.com/{path}"))
}

#[test]
fn github_url_of_remotes() {
    for r in ["git@github.com:o/r.git", "https://github.com/o/r", "https://github.com/o/r.git", "ssh://git@github.com/o/r.git"] {
        assert_eq!(github_url_of(r).as_deref(), Some("https://github.com/o/r"), "{r}");
    }
    assert_eq!(github_url_of("https://gitlab.com/o/r"), None);
}

/// The remote of the GitHub repo the PRs are on: `dv.remote` in the repo's git config (what you
/// said when dv asked: `ensure_remote`), else its only remote, else the one gh took for the
/// base repo (`gh-resolved`), else `origin`.
pub fn remote() -> String {
    let mut r = REMOTE.lock().unwrap_or_else(|e| e.into_inner());
    r.get_or_insert_with(|| found_remote(std::path::Path::new("."))).clone().unwrap_or_else(|| "origin".into())
}

/// What `remote` found, once looked (`None` in it: nothing says, so `origin`); what you chose
/// when dv asked (`ensure_remote`) replaces it.
static REMOTE: std::sync::Mutex<Option<Option<String>>> = std::sync::Mutex::new(None);

/// Branch `b` on the remote (`remote`), as git tracks it: `origin/main`.
pub fn remote_branch(b: &str) -> String {
    format!("{}/{b}", remote())
}

/// The remote's default branch's name (`main`): as `remote_head` says, else `main`. The one
/// rule for it.
pub fn default_branch() -> String {
    let remote = format!("{}/", remote());
    remote_head().and_then(|h| h.strip_prefix(&remote).map(str::to_owned)).unwrap_or_else(|| "main".into())
}

/// The remote's default branch (`<remote>/HEAD`), as git tracks it: asked of the remote once
/// when git doesn't know (a remote added by hand has no HEAD until then).
pub fn remote_head() -> Option<String> {
    let head = || git(&["rev-parse", "--abbrev-ref", &remote_branch("HEAD")]).ok().map(|s| s.trim().to_owned());
    head().or_else(|| {
        git(&["remote", "set-head", &remote(), "--auto"]).ok()?;
        head()
    })
}

/// The remote as `remote` finds it, in the repo at `dir`, if anything says.
fn found_remote(dir: &std::path::Path) -> Option<String> {
    if let Some(set) = git_config(dir, "dv.remote") {
        return Some(set);
    }
    let names: Vec<String> = git_in(dir, &["remote"]).ok()?.lines().map(str::to_owned).collect();
    if names.len() == 1 {
        return names.into_iter().next();
    }
    let resolved = git_in(dir, &["config", "--get-regexp", r"^remote\..*\.gh-resolved$"]).unwrap_or_default();
    resolved.lines().find_map(|l| {
        let (k, v) = l.split_once(' ')?;
        (v.trim() == "base").then(|| k.strip_prefix("remote.")?.strip_suffix(".gh-resolved").map(str::to_owned)).flatten()
    })
}

/// Before dv starts here: which remote is the GitHub repo the PRs are on, asked when nothing
/// says (several remotes), and kept in this repo's git config (`dv.remote`), not asked again.
pub fn ensure_remote() -> Result<()> {
    use std::io::{BufRead, IsTerminal, Write};
    if found_remote(std::path::Path::new(".")).is_some() || !std::io::stdin().is_terminal() {
        return Ok(());
    }
    let names: Vec<String> = git(&["remote"])?.lines().map(str::to_owned).collect();
    if names.is_empty() {
        return Ok(());
    }
    eprintln!("This repo has {} remotes: which is the GitHub repo its PRs are on? (kept as dv.remote in its git config)", names.len());
    for (i, n) in names.iter().enumerate() {
        eprintln!("  {}. {n}  {}", i + 1, git(&["remote", "get-url", n]).unwrap_or_default().trim());
    }
    // (A fork's usual setup: `upstream` the PRs' repo, `origin` yours.)
    let default = names.iter().position(|n| n == "upstream").or_else(|| names.iter().position(|n| n == "origin"));
    let pick = loop {
        eprint!("{}: ", default.map_or("number".to_owned(), |d| format!("number [{}]", d + 1)));
        _ = std::io::stderr().flush();
        let mut line = String::new();
        if std::io::stdin().lock().read_line(&mut line)? == 0 {
            bail!("no remote chosen");
        }
        match line.trim() {
            "" if default.is_some() => break default.unwrap_or(0),
            n => match n.parse::<usize>() {
                Ok(i) if (1..=names.len()).contains(&i) => break i - 1,
                _ => eprintln!("one of 1–{}", names.len()),
            },
        }
    };
    git(&["config", "dv.remote", &names[pick]])?;
    *REMOTE.lock().unwrap_or_else(|e| e.into_inner()) = Some(Some(names[pick].clone()));
    // gh too (its own `gh-resolved`): or it may take another repo for the PRs than dv fetches.
    let url = git(&["remote", "get-url", &names[pick]])?;
    let quiet = std::process::Stdio::null;
    _ = std::process::Command::new("gh").args(["repo", "set-default", url.trim()]).stdin(quiet()).stdout(quiet()).stderr(quiet()).status();
    Ok(())
}

pub fn merge_base(base: Option<&str>) -> Result<String> {
    let base = match base {
        Some(b) => b.to_owned(),
        // (`remote_head` already asked the remote: unknown, `main`, as `default_branch`'s.)
        None => remote_head().unwrap_or_else(|| "main".into()),
    };
    Ok(git(&["merge-base", &base, "HEAD"])
        .with_context(|| format!("no merge-base with {base}"))?
        .trim()
        .to_owned())
}

/// `paths` as git pathspecs taken literally.
fn literal(paths: &[&str]) -> Vec<String> {
    paths.iter().map(|p| format!(":(literal){p}")).collect()
}

/// Git's diff of what's tracked (`paths`: those only), parsed.
pub(crate) fn tracked_diff(base: &str, to: Option<&str>, context: u32, paths: &[&str]) -> Result<Vec<FileDiff>> {
    let u = format!("-U{context}");
    let specs = literal(paths);
    let mut args = vec![
        "-c", "core.quotepath=off", "diff", "--no-color", "--no-ext-diff", "-M",
        "--src-prefix=a/", "--dst-prefix=b/", &u, base,
    ];
    args.extend(to);
    args.push("--");
    args.extend(specs.iter().map(String::as_str));
    Ok(parse(&git(&args)?))
}

/// Diff `base` against commit `to` (else the working tree, its untracked files too), optionally
/// limited to `paths`.
pub fn diff(base: &str, to: Option<&str>, context: u32, paths: &[&str]) -> Result<Vec<FileDiff>> {
    let u = format!("-U{context}");
    let specs = literal(paths);
    let mut files = tracked_diff(base, to, context, paths)?;
    if to.is_some() {
        return Ok(files); // commits only: untracked files aren't in them
    }
    // Untracked files too, as new ones (git diff leaves them out): a file Claude, or you, just
    // created is part of what's being reviewed.
    let mut ls = vec!["ls-files", "--others", "--exclude-standard", "-z", "--"];
    ls.extend(specs.iter().map(String::as_str));
    // ponytail: one git per untracked file, capped; batch them if a repo has many.
    for p in git(&ls)?.split('\0').filter(|p| !p.is_empty()).take(100) {
        let out = Command::new("git")
            .args(["-c", "core.quotepath=off", "diff", "--no-index", "--no-color", "--no-ext-diff"])
            .args(["--src-prefix=a/", "--dst-prefix=b/", &u, "--", "/dev/null", p])
            .output()
            .context("running git")?; // exits 1: there are differences
        files.extend(parse(&String::from_utf8_lossy(&out.stdout)).into_iter().map(|f| FileDiff { meta: "untracked".into(), ..f }));
    }
    Ok(files)
}

pub fn parse(s: &str) -> Vec<FileDiff> {
    let mut files: Vec<FileDiff> = vec![];
    let (mut old, mut new, mut in_hunk) = (0u32, 0u32, false);
    for l in s.lines() {
        if let Some(rest) = l.strip_prefix("diff --git ") {
            let p = rest.rsplit_once(" b/").map_or(rest, |(_, b)| b).to_owned();
            files.push(FileDiff { path: p.clone(), old_path: p, meta: String::new(), lines: vec![], full: vec![], headers: vec![] });
            in_hunk = false;
            continue;
        }
        let Some(f) = files.last_mut() else { continue };
        if l.starts_with("@@ ") {
            let mut it = l.split_whitespace().skip(1);
            let mut num = || -> u32 {
                it.next().and_then(|s| s.get(1..)?.split(',').next()?.parse().ok()).unwrap_or(0)
            };
            (old, new, in_hunk) = (num(), num(), true);
            f.lines.push(Line { kind: Kind::Hunk, old: None, new: None, text: l.to_owned() });
            continue;
        }
        if !in_hunk {
            if let Some(p) = l.strip_prefix("--- a/") {
                f.old_path = p.to_owned();
            } else if let Some(p) = l.strip_prefix("+++ b/") {
                f.path = p.to_owned();
            } else if let Some(p) = l.strip_prefix("rename from ") {
                f.old_path = p.to_owned();
                f.meta = format!("renamed from {p}");
            } else if let Some(p) = l.strip_prefix("rename to ") {
                f.path = p.to_owned();
            } else if l.starts_with("new file") {
                f.meta = "new".into();
            } else if l.starts_with("deleted file") {
                f.meta = "deleted".into();
            } else if l.starts_with("Binary files") {
                f.meta = "binary".into();
            }
            continue;
        }
        let kind = match l.as_bytes().first() {
            Some(b'+') => Kind::Add,
            Some(b'-') => Kind::Del,
            Some(b'\\') => continue, // "\ No newline at end of file"
            _ => Kind::Ctx,
        };
        let (o, n) = match kind {
            Kind::Add => (None, Some(new)),
            Kind::Del => (Some(old), None),
            _ => (Some(old), Some(new)),
        };
        old += o.is_some() as u32;
        new += n.is_some() as u32;
        f.lines.push(Line { kind, old: o, new: n, text: l.get(1..).unwrap_or("").to_owned() });
    }
    // (Each file's whole diff, and its hunks' function context, from its lines as parsed.)
    files.iter_mut().for_each(FileDiff::prepare);
    files
}

#[cfg(test)]
pub const SAMPLE: &str = "\
diff --git a/src/a.rs b/src/a.rs
index 1..2 100644
--- a/src/a.rs
+++ b/src/a.rs
@@ -1,3 +1,3 @@ fn main
 fn main() {
-    old();
+    new_call(x);
 }
diff --git a/old.rs b/new.rs
similarity index 100%
rename from old.rs
rename to new.rs
diff --git a/img.png b/img.png
new file mode 100644
Binary files /dev/null and b/img.png differ
";

#[test]
fn parses() {
    let f = parse(SAMPLE);
    assert_eq!(f.len(), 3);
    let k: Vec<_> = f[0].lines.iter().map(|l| (l.kind, l.old, l.new)).collect();
    assert_eq!(k, [
        (Kind::Hunk, None, None),
        (Kind::Ctx, Some(1), Some(1)),
        (Kind::Del, Some(2), None),
        (Kind::Add, None, Some(2)),
        (Kind::Ctx, Some(3), Some(3)),
    ]);
    assert_eq!(f[0].lines[3].text, "    new_call(x);");
    assert_eq!((f[1].old_path.as_str(), f[1].path.as_str()), ("old.rs", "new.rs"));
    assert_eq!(f[2].meta, "binary");
}

#[test]
fn words() {
    let (a, b) = word_diff("    let a = 1;", "    let ab = 3;").unwrap();
    assert_eq!((a, b), (vec![(8, 9), (12, 13)], vec![(8, 10), (13, 14)]));
    assert!(word_diff("fn alpha() {}", "struct Beta;").is_none()); // nothing in common
    assert_eq!(hunk_label("@@ -1,4 +12,7 @@ fn main"), Some((12, 7, "fn main".into())));
}

#[test]
fn hunk_windows() {
    // 30 lines, changes at 10 and 25: two hunks at 3 lines of context.
    let full: Vec<Line> = (0..30u32)
        .map(|i| {
            let kind = if i == 10 || i == 25 { Kind::Add } else { Kind::Ctx };
            Line { kind, old: (kind == Kind::Ctx).then_some(i + 1), new: Some(i + 1), text: String::new() }
        })
        .collect();
    assert_eq!(hunks(&full, 3), [(10, 10), (25, 25)]);
    let windows = |extra: fn(usize) -> i64| merge_windows(hunks(&full, 3).into_iter().map(|(a, b)| widen(a, b, 3, extra(a), a)).collect(), full.len(), false);
    assert_eq!(windows(|_| 0), [(7, 13, vec![10]), (22, 28, vec![25])]);
    // Expanding the first hunk by 10 reaches the second: they merge.
    assert_eq!(windows(|a| if a == 10 { 10 } else { 0 }), [(0, 28, vec![10, 25])]);
    let lines = shown(&full, &windows(|_| 0), &[(8, " fn x".into())]);
    assert_eq!(lines[0].text, "@@ -8,6 +8,7 @@ fn x");
    assert_eq!(lines.len(), 2 + 7 + 7);
}

/// A new repo for a test, in the temp dir (named after `name` and the process): `main`, an
/// identity of its own (CI has none), none of the user's signing or hooks.
#[cfg(test)]
pub fn scratch_repo(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("dv-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    git_in(&dir, &["init", "-q", "-b", "main"]).unwrap();
    for (k, v) in [("user.name", "t"), ("user.email", "t@t"), ("commit.gpgsign", "false"), ("core.hooksPath", "/dev/null")] {
        git_in(&dir, &["config", k, v]).unwrap();
    }
    dir
}

#[test]
fn which_remote() {
    let dir = scratch_repo("remotes");
    let found = || found_remote(&dir);
    assert_eq!(found(), None); // none
    git_in(&dir, &["remote", "add", "upstream", "https://github.com/o/r.git"]).unwrap();
    assert_eq!(found().as_deref(), Some("upstream")); // the only one
    git_in(&dir, &["remote", "add", "fork", "https://github.com/me/r.git"]).unwrap();
    assert_eq!(found(), None); // several, nothing says: dv asks
    git_in(&dir, &["config", "remote.upstream.gh-resolved", "base"]).unwrap();
    assert_eq!(found().as_deref(), Some("upstream")); // gh's base repo
    git_in(&dir, &["config", "dv.remote", "fork"]).unwrap();
    assert_eq!(found().as_deref(), Some("fork")); // what you said
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn gits_reason_first() {
    // A branch taken: "fatal: …" first, not "Preparing worktree …" (a message shows its first line).
    let dir = scratch_repo("reason-first");
    git_in(&dir, &["commit", "-q", "--allow-empty", "-m", "first"]).unwrap();
    git_in(&dir, &["branch", "taken"]).unwrap();
    let wt = dir.with_extension("wt");
    let e = format!("{:#}", git_in(&dir, &["worktree", "add", "-b", "taken", &wt.to_string_lossy()]).unwrap_err());
    let first = e.lines().next().unwrap_or("");
    assert!(first.contains("fatal: a branch named 'taken' already exists"), "{e}");
    _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_branch_pushes_to_its_own_name() {
    // Started from origin/main, it tracks `main`, but pushes as itself; one tracking the PR's
    // branch (gh's checkout of a fork's, named apart) pushes to the PR's.
    let d = std::env::temp_dir().join(format!("dv-push-target-{}", std::process::id()));
    _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    git_in(&d, &["init", "-q"]).unwrap();
    for (k, v) in [("branch.feat.remote", "origin"), ("branch.feat.merge", "refs/heads/main"), ("branch.amy-fix.remote", "origin"), ("branch.amy-fix.merge", "refs/heads/fix")] {
        git_in(&d, &["config", k, v]).unwrap();
    }
    git_in(&d, &["remote", "add", "origin", "git@github.com:amy/r.git"]).unwrap();
    assert_eq!(push_target(&d, "feat", None), Some(("origin".into(), "feat".into())));
    // (A fork PR's head is `main` too: not this one's, in another repo.)
    assert_eq!(push_target(&d, "feat", Some(("main", "bo/r"))), Some(("origin".into(), "feat".into())));
    assert_eq!(push_target(&d, "amy-fix", Some(("fix", "amy/r"))), Some(("origin".into(), "fix".into())));
    _ = std::fs::remove_dir_all(&d);
}

/// How a diff moved lines, by file: its hunks (old start, old count, new start, new count).
pub type Moves = std::collections::HashMap<String, Vec<(u32, u32, u32, u32)>>;

/// Line `n` at the PR's head, here: past the `moves` above it (their lines added less
/// removed); in one (edited here), that hunk's first line.
pub fn moved(moves: &[(u32, u32, u32, u32)], n: u32) -> u32 {
    let mut shift: i64 = 0;
    for &(os, ol, ns, nl) in moves {
        // (No lines removed: lines added after line `os`.)
        let end = if ol == 0 { os + 1 } else { os + ol };
        if n >= end {
            shift += nl as i64 - ol as i64;
        } else if ol > 0 && n >= os {
            return ns.max(1);
        } else {
            break;
        }
    }
    (n as i64 + shift).max(1) as u32
}

/// The hunks of a diff (`diff::parse`'s, its paths as the shown diff's), by file: each from its
/// header, `@@ -os,ol +ns,nl @@`.
pub fn hunks_by_file(files: &[FileDiff]) -> Moves {
    let range = |s: &str| -> Option<(u32, u32)> {
        let (a, b) = s.split_once(',').unwrap_or((s, "1"));
        Some((a.parse().ok()?, b.parse().ok()?))
    };
    let hunk = |text: &str| {
        let mut parts = text.strip_prefix("@@ -")?.split(' ');
        let (os, ol) = range(parts.next()?)?;
        let (ns, nl) = range(parts.next()?.strip_prefix('+')?)?;
        Some((os, ol, ns, nl))
    };
    files.iter().map(|f| (f.path.clone(), f.lines.iter().filter(|l| l.kind == Kind::Hunk).filter_map(|l| hunk(&l.text)).collect())).collect()
}

#[test]
fn status_lists_each_new_file_whatever_the_config() {
    let d = std::env::temp_dir().join(format!("dv-status-{}", std::process::id()));
    _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(d.join("newmod")).unwrap();
    let ds = d.to_string_lossy().into_owned();
    git(&["-C", &ds, "init", "-q"]).unwrap();
    git(&["-C", &ds, "config", "status.showUntrackedFiles", "no"]).unwrap();
    std::fs::write(d.join("newmod/a.rs"), "a").unwrap();
    std::fs::write(d.join("newmod/b.rs"), "b").unwrap();
    let s = git(&["-C", &ds, "status", "--porcelain"]).unwrap();
    assert_eq!(s.lines().collect::<Vec<_>>(), ["?? newmod/a.rs", "?? newmod/b.rs"]);
    // A check of tracked files only still says so.
    assert_eq!(git(&["-C", &ds, "status", "--porcelain", "--untracked-files=no"]).unwrap(), "");
    std::fs::remove_dir_all(&d).unwrap();
}
