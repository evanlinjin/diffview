//! `dv list`: what needs you (ranked, `todo.rs`), the repo's open PRs, (`gn` / `gp`) the ones with a
//! local worktree, and the replacements Claude has drafted (unpublished); `Enter` reviews one,
//! and quitting that review comes back here.
use crate::gh;
use crate::theme::{Theme, Ui};
use anyhow::{Context, Result};
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::{Alignment, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui::{DefaultTerminal, Frame};
use crate::batch;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

mod card;
use card::*;
pub mod issues;
mod todo;
pub(crate) mod github;
mod draw;
use draw::{draw_help, draw_keys, status_bar, top_bar};
mod keys;
mod marks;
mod nav;
mod todos;
use {keys::*, marks::*, nav::*, todos::*};
pub(crate) use github::{Extra, Listed};
#[cfg(test)]
mod tests;

/// PRs looked up on GitHub, by number (`None`: not to be had).
type Lookups = Vec<(u64, Option<Listed>)>;
/// By PR, in its worktree: (changed files, commits beyond the PR's head, when that head was made).
type Unpushed = HashMap<u64, (usize, usize, Option<i64>)>;
type Checks = anyhow::Result<github::ListChecks>;
/// The open PRs, as fetched (in the background).
type Fetched = Result<Vec<Listed>>;

/// You, and what GitHub says of each PR beyond its card (`github::list_extra`).
type Extras = anyhow::Result<(String, HashMap<u64, Extra>)>;

#[derive(Default)]
pub struct List {
    /// The card selected, the filter, the tab (`nav.rs`).
    nav: Nav<Tab>,
    prs: Vec<Listed>,
    ui: Ui,
    /// Flags each PR opens with, for the status bar (e.g. "-wb").
    flags: String,
    order: Order,
    /// Oldest / smallest / lowest first instead.
    rev: bool,
    /// CI check counts, still on their way (they take a few seconds for a busy repo).
    checks: Option<Receiver<Checks>>,
    /// The PRs fetched again in the background (`watch_github`), to show without a wait.
    fresh: Option<(mpsc::Sender<Fetched>, Receiver<Fetched>)>,
    /// PR worktrees: number → (dir, branch or `None` when detached).
    local: HashMap<u64, (PathBuf, Option<String>)>,
    /// Replacements (`replace.rs`), as cards (`number`: the replacement's), and their records.
    reps: Vec<Listed>,
    /// The done tab's merged and closed PRs: fetched the first time it's shown (and on `R`).
    done: Option<Vec<Listed>>,
    done_rx: Option<Receiver<Result<Vec<Listed>>>>,
    /// How many it asks for: `DONE_MAX` more each time you reach the end.
    done_limit: usize,
    rep_of: HashMap<u64, crate::replace::Record>,
    /// Replacements Claude is drafting: how each is going, and the news on its way.
    drafting: HashMap<u64, batch::Status>,
    draft_rx: Vec<Receiver<(u64, batch::Status)>>,
    /// When the replacements' records last changed, to see that. (Those being drafted by
    /// another dv: their claims, in `running_reps`.)
    reps_changed: Option<std::time::SystemTime>,
    /// Claude's suggestion of how to group marked PRs into replacements, on its way.
    /// (Its `Work`: counted till what it suggests is read, here.)
    group_rx: Option<(batch::Work, Receiver<anyhow::Result<batch::Groups>>)>,
    /// Requests held back (`holds`), counted as dv's work.
    held: Option<batch::Work>,
    /// A key that asks to be pressed again (`D` on this PR's worktree, `a`, `q`): any other
    /// key calls it off.
    confirm: Option<(char, u64)>,
    /// PRs marked (`m`) for Claude to review: kept in dv's directory (`marked.json`), so they
    /// outlast a `dv list`; and what was saved last.
    marked: HashSet<u64>,
    marked_saved: HashSet<u64>,
    /// The marks a save of failed (said once, not tried again till they change).
    marks_failed: Option<HashSet<u64>>,
    /// Claude's reviews from here (`a`): how each is going, and the news on its way.
    batch: HashMap<u64, batch::Status>,
    batch_rx: Vec<Receiver<(u64, batch::Status)>>,
    /// Who asked each (`Some`: you, `a a`, with your instructions; `None`: auto), for asking it
    /// again once held back.
    batch_extra: HashMap<u64, Option<String>>,
    /// What each of those is (a review, an update to one, answers), for the cards.
    batch_task: HashMap<u64, batch::Task>,
    /// The todo tab: you (your login) and what GitHub says beyond the cards (on its way, like
    /// `checks`); what needs you, in order, and whether Claude's ranking of it is stale; the
    /// last ranking, and the next on its way (`R` there, or by itself when it's old).
    me: String,
    extra: HashMap<u64, Extra>,
    extra_rx: Option<Receiver<Extras>>,
    /// The selected PR, looked up on GitHub in the background for Enter (`prefetch`).
    pr_cache: PrCache,
    /// The PR selected, since when, and whether it's been looked up.
    prefetched: (Option<u64>, Option<std::time::Instant>, bool),
    /// PRs not in the list that it needs (worktrees', marked ones): as looked up (`gone_news`;
    /// ones not open kept, as they stay so), the lookups under way, and for which.
    gone: HashMap<u64, Listed>,
    gone_rx: Vec<Receiver<Lookups>>,
    gone_pending: HashSet<u64>,
    /// What needs you: in order, Claude's ranking, what's deferred (`todos.rs`).
    todos: Todos,
    /// Rank (again) once what's needed is in (`r r` on the todo tab, asked before it was).
    want_rank: bool,
    /// What Claude is doing, by PR, in any dv (its markers: `watch_running`), and when they
    /// were last looked at.
    running: HashMap<u64, String>,
    /// The same for replacements (and new PRs), by id: Claude at it in a pane in its worktree.
    running_reps: HashMap<u64, String>,
    running_checked: Option<std::time::Instant>,
    /// Auto (`C`, kept in git config `dv.auto`): Claude does its part on what needs you, green
    /// drafts are marked ready, and the list is ranked again (`auto_run`). What it's done, once
    /// each: (PR, head, what).
    auto_done: HashSet<(u64, String, &'static str)>,
    /// What's not pushed in each PR worktree (`scan_unpushed`): changed files, commits beyond
    /// the PR's head, and when that head was made.
    unpushed: Unpushed,
    /// That scan, under way (in the background: a few git runs a worktree add up), and whether
    /// to scan again when it's done (asked for meanwhile).
    unpushed_rx: Option<Receiver<Unpushed>>,
    rescan: bool,
    /// The states of PRs that deferrals wait on and that aren't listed.
    others: HashMap<u64, String>,
    /// Those being looked up (in the background: a GitHub call each).
    others_rx: Vec<Receiver<Vec<(u64, String)>>>,
    others_pending: HashSet<u64>,
    /// The window is wide enough for cards in two zones (set by `draw`; cards are 3 lines then).
    wide: bool,
    /// PRs Claude has a review of, and when its reviews directory last changed: a review
    /// written from a PR's view (or still being, in Claude's pane) shows up as it lands.
    reviewed: HashSet<u64>,
    /// How many days without the author's answer make a PR stalled (`git config dv.stalledDays`).
    stalled_days: i64,
    /// Claude's comments on each PR not resolved yet, and whether it reviewed an older head (its
    /// review read: `find_todo`; `None`: the file won't read).
    claude_open: HashMap<u64, Option<(usize, bool)>>,
    reviews_dir: Option<std::path::PathBuf>,
    reviews_mtime: Option<std::time::SystemTime>,
    /// PRs with something you haven't seen (`fresh`).
    new: HashSet<u64>,
    /// PRs Claude's review would close, and why: the "can close" tab.
    closable: HashMap<u64, String>,
    /// PRs Claude's review would replace with one of its own, and why (auto drafts it).
    replaceable: HashMap<u64, String>,
    /// Your PRs' heads as their descriptions were last checked against (auto: one that's moved
    /// has Claude check it again), kept in dv's directory (`described.json`).
    described: HashMap<u64, String>,
    /// The repo, for the reviews' worktrees.
    root: PathBuf,
    pub msg: String,
    /// The last news `say` said (said over by news; what else is said stays).
    said: String,
}

/// What was picked: the PR (one with a worktree opens there, as it was made: `review`).
pub struct Pick {
    pub number: u64,
    /// It's a replacement (`number` is its own): it opens in its worktree.
    pub replacement: bool,
    /// Merge it (`M M`) instead.
    pub merge: bool,
    /// The issues instead (`I I`): no PR.
    pub issues: bool,
    /// The PR as GitHub has it, if the list looked it up just now (while it was selected): the
    /// review needn't wait on that.
    pub pr: Option<gh::Pr>,
}

/// PRs looked up while selected (`prefetch`), and when.
type PrCache = std::sync::Arc<std::sync::Mutex<HashMap<u64, (std::time::Instant, gh::Pr)>>>;

impl List {
    /// Claude at work from here: reviews under way or queued, replacements or new PRs being
    /// drafted, a ranking asked (each lost, or left half done, if dv quits).
    pub fn busy(&self) -> bool {
        // (All of this dv's, the issues list's and a view's left at work too: `batch::at_work`.)
        batch::at_work() || self.holds()
    }

    /// Yours held back (Claude was at it), to be asked again: not dropped unasked.
    fn holds(&self) -> bool {
        self.batch.iter().any(|(n, s)| matches!(s, batch::Status::Busy(..)) && self.batch_extra.get(n).is_some_and(Option::is_some))
    }

    pub fn new(flags: String) -> List {
        List {
            ui: Theme::load().ui(),
            flags,
            todos: Todos::of(crate::todo::Of::Prs),
            stalled_days: crate::diff::git(&["config", "--get", "dv.stalledDays"]).ok().and_then(|v| v.trim().parse().ok()).unwrap_or(14),
            wide: true,
            reviews_dir: crate::claude::dv_dir().ok().map(|d| d.join("reviews")),
            root: std::env::current_dir().unwrap_or_default(),
            ..Default::default()
        }
    }

    /// Show the list until a PR is picked (`Some`) or the user quits (`None`).
    pub fn run(&mut self, term: &mut DefaultTerminal) -> Result<Option<Pick>> {
        // As saved: another dv list of this repo (or the issues list) may have changed them meanwhile.
        self.todos.auto = Todos::auto_setting();
        self.marked = load_marks();
        self.prefetched = (None, None, true); // what's selected is looked up again
        self.marked_saved = self.marked.clone();
        // From GitHub again in the background while it's open (and now, back from a PR: you may
        // have changed it).
        match &self.fresh {
            None => self.watch_github(),
            Some((tx, _)) => {
                let tx = tx.clone();
                std::thread::spawn(move || _ = tx.send(github::list()));
            }
        }
        if self.prs.is_empty() {
            self.refresh(term)?;
            if !self.marked.is_empty() && self.msg.is_empty() {
                self.msg = format!("{} marked from before: a a or A A acts on them; m unmarks", self.marked.len());
            }
        }
        // (The cursor on the card it was on, as through what comes in below.)
        let keep = self.selected();
        self.find_new(); // back from a PR: that one's seen now
        self.load_reps();
        self.worktrees_changed(); // a review there may have made one; what's left unpushed
        self.find_todo(); // and what you did there may have seen to it
        self.select_card(keep);
        loop {
            // (Failed: tried again once the marks change, not every turn of the loop.)
            if self.marked == self.marked_saved {
                self.marks_failed = None;
            }
            if self.marked != self.marked_saved && self.marks_failed.as_ref() != Some(&self.marked) {
                // On what's saved now: another dv list of this repo may have marked some too.
                // (As saved only once they are: failed, still to save, next time.)
                match save_marks(&self.marked_saved, &self.marked) {
                    Ok(now) => (self.marked, self.marked_saved, self.marks_failed) = (now.clone(), now, None),
                    Err(e) => (self.msg, self.marks_failed) = (format!("couldn't save the marks: {e}"), Some(self.marked.clone())),
                }
            }
            term.draw(|f| self.draw(f))?;
            // What comes in below may change the list under the cursor: it stays on its card
            // (`select_card`, after it all; your own keys, after, move it as they do).
            let mut keep = self.selected();
            // Your own deferral (Claude read when), first, while the cursor's still where it
            // was: on the card it moved, the cursor stays put, on what's next.
            if self.until_news() {
                keep = None;
            }
            self.batch_news();
            self.watch_reviews();
            self.todo_news();
            self.unpushed_news();
            self.gone_news();
            self.prefetch();
            self.others_news();
            // A deferral (or a wait) whose time's come: back.
            if self.todos.due(crate::claude::now_secs()) {
                self.find_todo();
            }
            if self.watch_running() {
                self.worktrees_changed(); // what it finished with may be waiting to be pushed (another dv's: a worktree made)
                self.find_todo(); // Claude started or finished somewhere: its item moves
            }
            // A replacement drafted, or its draft changed, from anywhere: show it.
            let changed = crate::replace::changed();
            if changed != self.reps_changed {
                self.reps_changed = changed;
                self.load_reps();
                self.find_todo(); // drafting (in any dv), or drafted: where they go on it
            }
            if let Some(Ok(res)) = self.group_rx.as_ref().map(|g| g.1.try_recv()) {
                self.group_rx = None;
                self.draft_groups(term, res);
            }
            // The done tab, the first time it's shown: its PRs fetched; at its end (unfiltered),
            // more of them, if there may be.
            let shown = self.done.as_ref().map(Vec::len);
            let at_end = self.nav.query.is_empty() && shown.is_some_and(|n| n >= self.done_limit && self.nav.sel + 1 >= n);
            if self.nav.tab == Tab::Done && (self.done.is_none() || at_end) && self.done_rx.is_none() {
                self.done_limit = match shown {
                    Some(_) => self.done_limit.saturating_add(github::DONE_MAX),
                    None => github::DONE_MAX,
                };
                let limit = self.done_limit;
                let (tx, rx) = mpsc::channel();
                std::thread::spawn(move || _ = tx.send(github::done(limit)));
                (self.done_rx, self.msg) = (Some(rx), "fetching the merged and closed PRs…".into());
            }
            if let Some(Ok(res)) = self.done_rx.as_ref().map(Receiver::try_recv) {
                self.done_rx = None;
                // (Failed: what it had, said; R asks again. Its own message cleared, not others'.)
                match res {
                    Ok(prs) => {
                        self.done = Some(prs);
                        if self.msg.starts_with("fetching the merged") {
                            self.msg.clear();
                        }
                    }
                    Err(e) => {
                        self.msg = format!("merged and closed PRs: {e:#} (R tries again)");
                        self.done.get_or_insert_default();
                        self.done_limit = usize::MAX; // (not asked again till R)
                    }
                }
            }
            // Quietly: what you're reading stays (an error just waits for the next try).
            if let Some(Ok(Ok(prs))) = self.fresh.as_ref().map(|(_, rx)| rx.try_recv()) {
                self.apply_list(Ok(prs), true);
            }
            if let Some(Ok(res)) = self.checks.as_ref().map(Receiver::try_recv) {
                self.checks = None;
                match res {
                    // (One GitHub said nothing of keeps what it had.)
                    Ok(mut by_pr) => self.prs.iter_mut().for_each(|p| {
                        if let Some((c, o, h)) = by_pr.remove(&p.number) {
                            (p.checks, p.optional_failing, p.checks_head) = (Some(c), o, h);
                        }
                    }),
                    Err(e) => self.msg = format!("checks: {e:#}"),
                }
                self.find_todo(); // green checks: ready to merge
            }
            self.select_card(keep);
            // (Counted as dv's work while any is, for the issues list's q too: after the news,
            // before a key can leave.)
            if self.holds() != self.held.is_some() {
                self.held = self.holds().then(batch::Work::new);
            }
            if !event::poll(Duration::from_millis(100))? {
                continue;
            }
            let k = match event::read()? {
                Event::Key(k) if k.kind == KeyEventKind::Press => k,
                Event::Mouse(m) => match self.mouse(m) {
                    // A double-click on a card opens it, as Enter.
                    true => KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
                    false => continue,
                },
                _ => continue,
            };
            match self.key(k) {
                Some(Do::Quit) => return Ok(None),
                Some(Do::Open(n)) => {
                    // A replacement's card: it, its view; published, its PR (one view a PR: reviewed in
                    // its one checkout, `pr_checkout`, brought up to the PR, as from its PR's card).
                    let (n, replacement) = match self.selected() {
                        Some((m, true)) if m == n => self.card_pr().map_or((n, true), |p| (p, false)),
                        _ => (n, false),
                    };
                    // Used once: after the review it may have moved on (a push), so it's looked up again.
                    let pr = self.pr_cache.lock().ok().and_then(|mut c| c.remove(&n)).filter(|(t, _)| t.elapsed().as_secs() < 120).map(|(_, p)| p);
                    return Ok(Some(Pick { number: n, replacement, merge: false, issues: false, pr }));
                }
                Some(Do::Merge(n)) => {
                    return Ok(Some(Pick { number: n, replacement: false, merge: true, issues: false, pr: None }));
                }
                Some(Do::Issues) => return Ok(Some(Pick { number: 0, replacement: false, merge: false, issues: true, pr: None })),
                Some(Do::Refresh) => {
                    self.done = None; // (fetched again when it's shown)
                    self.refresh(term)?;
                }
                Some(Do::Review(prs)) => {
                    // Instructions for every one of these reviews, if you have any. In zellij the
                    // editor gets a pane beside the list; elsewhere it takes the terminal.
                    let which = prs.iter().map(|n| format!("#{n}")).collect::<Vec<_>>().join(" ");
                    let what = format!("instructions for Claude's reviews of {which} (optional)");
                    let Some(extra) = self.instructions(term, "review", &what) else { continue };
                    // From the todo tab, what's due on each (answers, an update, a review).
                    let prs: Vec<(u64, batch::Task)> = prs.into_iter().map(|n| (n, if self.nav.tab == Tab::Todo { self.todo_task(n) } else { batch::Task::Review })).collect();
                    let with = if extra.is_empty() { "" } else { ", with your instructions" };
                    let done: Vec<u64> = prs.iter().map(|p| p.0).collect();
                    self.msg = format!("Claude is {}{with}, {} at a time", self.start_batch(prs, Some(extra)), batch::AT_ONCE);
                    self.marked.retain(|n| !done.contains(n)); // (what wasn't acted on stays marked)
                }
                // One draft's (one PR, or PRs one draft replaces): it. Several: Claude suggests
                // how to group them first.
                Some(Do::Replace(prs)) if crate::replace::one_draft(&prs) => self.draft_groups(term, Ok(vec![(prs, String::new())])),
                Some(Do::Replace(prs)) => {
                    let about = |n: u64| self.prs.iter().find(|p| p.number == n).map(|p| (n, p.title.clone(), p.author.clone(), p.base.clone()));
                    let prs = prs.into_iter().map(|n| about(n).unwrap_or((n, String::new(), String::new(), String::new()))).collect();
                    self.msg = "Claude is looking at how to group them (one replacement per group)…".into();
                    self.group_rx = Some((batch::Work::new(), batch::group(prs, self.root.clone())));
                }
                Some(Do::AskRebase(n)) => self.ask_rebase(term, n),
                Some(Do::PostWait(n, text)) => {
                    let what = format!("comment on #{n} saying what it waits on (dv reads it back, yours and others')");
                    if let Some(body) = self.edit_text(term, &what, &text, false) {
                        self.msg = match gh::conversation_comment(n, &body) {
                            Ok(()) => format!("posted on #{n}: {}", body.lines().next().unwrap_or("")),
                            Err(e) => format!("not posted: {e:#}"),
                        };
                    }
                }
                Some(Do::Nudge(n)) => self.nudge(term, n),
                Some(Do::DeferUntil(key)) => {
                    let what = "defer it until… (e.g. #2380 is merged, CI is green, @amy approves, someone else reviews it, the author pushes, #2380 gets a push, 3 days; \"…, or 2 weeks\": whichever first)";
                    if let Some(text) = self.edit_text(term, what, "", false) {
                        self.defer_until(key, &text);
                    }
                }
                Some(Do::NewPr) => self.new_pr(term),
                Some(Do::RemoveReplacement(id)) => {
                    self.msg = crate::replace::remove(id, &self.root).unwrap_or_else(|e| format!("{e:#}"));
                    self.load_reps();
                    self.nav.clamp(self.shown().len());
                }
                Some(Do::Remove(n)) => {
                    let res = crate::remove_worktree(n, false);
                    // Git's worktrees as they are now, either way (removed, or deleted by hand and
                    // let go); one gone, a PR listed only for it (closed, merged) with it.
                    self.worktrees_changed();
                    if !self.local.contains_key(&n) {
                        self.prs.retain(|p| p.number != n || p.open());
                        self.nav.clamp(self.shown().len());
                    }
                    self.msg = res.unwrap_or_else(|e| format!("{e:#}"));
                }
                None => {}
            }
        }
    }

    /// Your instructions to Claude for `kind` of task, in your editor, starting from the last
    /// ones (kept if left as they are). In zellij the editor gets a pane beside the list;
    /// elsewhere it takes the terminal. `None`: cancelled (`:cq`), or it failed (said so).
    fn instructions(&mut self, term: &mut DefaultTerminal, kind: &str, what: &str) -> Option<String> {
        said(instructions(term, kind, what), &mut self.msg)
    }

    /// Your editor on `prefill` (kept as is if you leave it: `untouched_ok`), as `instructions`
    /// opens it. `None`: cancelled, or it failed (said so).
    fn edit_text(&mut self, term: &mut DefaultTerminal, what: &str, prefill: &str, allow_empty: bool) -> Option<String> {
        said(edit(term, what, prefill, allow_empty, true), &mut self.msg)
    }

    /// Marks on PRs closed or merged go (ones not looked up yet stay).
    pub(super) fn prune_marks(&mut self) {
        self.marked.retain(|n| self.prs.iter().find(|p| p.number == *n).is_none_or(|p| !matches!(p.state.as_str(), "CLOSED" | "MERGED")));
    }

    /// Claude does each task on its PR in the background (`a a`, auto): what it's doing, said.
    /// `prs`' runs, with your instructions (`Some`: you asked, `a a`), or auto's (`None`).
    pub(super) fn start_batch(&mut self, prs: Vec<(u64, batch::Task)>, extra: Option<String>) -> String {
        // A worktree as it was made; a new one as dv list's flags say (-b: on the PR's branch).
        // Fixing CI makes changes to push: on the PR's branch, always.
        let on_branch = |n| self.local.get(&n).map_or(self.flags.contains('b'), |w| w.1.is_some());
        let prs: Vec<(u64, bool, batch::Task)> = prs.into_iter().map(|(n, t)| (n, on_branch(n) || t == batch::Task::FixChecks, t)).collect();
        let doing: Vec<String> = prs.iter().map(|(n, _, t)| format!("{} #{n}", t.doing())).collect();
        for (n, _, t) in &prs {
            self.batch_task.insert(*n, t.clone());
            self.batch_extra.insert(*n, extra.clone()); // (who asked, and with what: for asking again)
            // Queued now, not once its news comes: what looks at it next sees it under way.
            self.batch.insert(*n, batch::Status::Queued);
        }
        self.batch_rx.push(batch::start(prs, self.root.clone(), extra.unwrap_or_default()));
        doing.join(", ")
    }

    /// `N N`: Claude drafts a new PR doing what you write (in your editor), unpublished: on its
    /// own branch in its own worktree, on the drafts tab as it goes.
    fn new_pr(&mut self, term: &mut DefaultTerminal) {
        let what = "a new PR for Claude to draft: what it should do (issues by #N: Claude reads them); unpublished until you publish it";
        // On a todo item whose CI fails through no fault of its own: the fix Claude had in mind.
        // (A PR's: not a replacement's card, whose number is the PR it replaces'.)
        let n = self.selected().filter(|s| !s.1 && self.nav.tab == Tab::Todo).map(|s| s.0);
        let head = |n: u64| self.extra.get(&n).map(|e| e.head_oid.clone());
        let note = n.and_then(|n| Some((n, crate::claude::ci_note(n, &head(n)?)?))).filter(|(_, c)| !c.task.is_empty());
        let prefill = note.as_ref().map_or(String::new(), |(n, c)| c.prefill(*n));
        let Some(task) = self.edit_text(term, what, &prefill, false).filter(|t| !t.trim().is_empty()) else { return };
        match start_new_pr(&task, &self.root) {
            Ok((id, rx)) => {
                if let Some((n, _)) = note {
                    crate::claude::ci_fix_drafted(n); // not offered again
                }
                self.draft_under_way(id, rx);
                self.load_reps();
                self.msg = format!("Claude is drafting {}: the drafts tab shows it (Enter there reviews it, S publishes it)", crate::replace::label(id));
            }
            Err(e) => self.msg = format!("couldn't start a new PR: {e:#}"),
        }
    }

    /// `b b`: ask PR `n`'s author for a rebase (a comment, after your editor), then defer it
    /// on the todo tab until it changes (a push brings it back).
    fn ask_rebase(&mut self, term: &mut DefaultTerminal, n: u64) {
        let base = self.prs.iter().find(|p| p.number == n).map_or("its base".to_owned(), |p| format!("`{}`", p.base));
        let what = format!("comment asking for a rebase of #{n} (posted on its conversation)");
        let Some(body) = self.edit_text(term, &what, &format!("Needs rebase: this conflicts with {base} now."), false) else { return };
        let pr = gh::Pr { number: n, ..Default::default() };
        if let Err(e) = gh::conversation_comment(pr.number, &body) {
            return self.msg = format!("not posted: {e:#}");
        }
        self.msg = format!("asked for a rebase of #{n}");
        let key = self.todos.items.iter().find(|it| !it.is_rep() && it.number == n).map(crate::todo::Item::key);
        if key.is_some_and(|k| self.todos.defer(&k, crate::claude::now_secs() + 7 * 86400, None, 0)) {
            self.msg += "; deferred on the todo tab until it changes";
            self.save_defer();
        }
    }

    /// Draft a replacement for each group, after your editor: the groups (Claude's suggestion,
    /// for several PRs, a line each), then instructions for all of them.
    fn draft_groups(&mut self, term: &mut DefaultTerminal, groups: Result<batch::Groups>) {
        let (groups, why) = match groups {
            Ok(g) => (g, String::new()),
            Err(e) => (vec![], format!("{e:#}")),
        };
        let suggested = batch::groups_text(&self.group_notes(&groups));
        let mut groups: Vec<Vec<u64>> = groups.iter().map(|g| g.0.clone()).collect();
        if groups.len() > 1 || groups.first().is_some_and(|g| !crate::replace::one_draft(g)) || !why.is_empty() {
            let what = match why.is_empty() {
                true => "replacements to draft: one per line, the PRs it replaces (Claude's suggestion; change it as you like, # notes are ignored)".to_owned(),
                false => format!("replacements to draft, one per line (Claude couldn't suggest any: {why})"),
            };
            match edit(term, &what, &suggested, false, true) {
                Ok(Some(text)) => groups = batch::parse_groups_text(&text),
                Ok(None) => return self.msg = "cancelled".into(),
                Err(e) => return self.msg = format!("{e:#}"),
            }
        }
        // Each as the draft it drafts, one per draft (two groups a draft replaces from: one);
        // not one Claude's at, nor one published.
        let mut merged: Vec<Vec<u64>> = vec![];
        // (Sharing any PR, a draft's too, as `target` has them: one draft, however they chain.)
        for g in groups.iter().filter(|g| !g.is_empty()) {
            let mut g = crate::replace::target(g);
            while let Some(i) = merged.iter().position(|m| m.iter().any(|n| g.contains(n))) {
                let m = merged.remove(i);
                let rest: Vec<u64> = g.into_iter().filter(|n| !m.contains(n)).collect();
                g = crate::replace::target(&[m, rest].concat());
            }
            merged.push(g);
        }
        let mut not = vec![];
        let mut groups = vec![];
        for g in merged {
            match crate::replace::refused(&g) {
                _ if self.rep_busy(g[0]) => not.push(format!("Claude is already at work on {}", crate::replace::label(g[0]))),
                Some(why) => not.push(why),
                None => groups.push(g),
            }
        }
        if groups.is_empty() {
            return self.msg = if not.is_empty() { not.join("; ") } else { "nothing to draft".into() };
        }
        let which: Vec<String> = groups.iter().map(|g| g.iter().map(|&n| crate::replace::shown(n)).collect::<Vec<_>>().join("+")).collect();
        let what = format!("instructions for Claude's replacement of {} (optional)", which.join(", "));
        // Drafted already: what else you want of it (asked of its drafts), not your instructions
        // for first drafts (nor saved as them); any first drafts among them get those.
        let extra = match groups.iter().any(|g| crate::replace::redrafts(g[0])) {
            true => self.edit_text(term, &format!("what else Claude should do in its redraft of {} (optional; first drafts get your instructions for replacements)", which.join(", ")), "", true),
            false => self.instructions(term, "replace", &what),
        };
        let Some(extra) = extra else { return };
        self.msg = format!("Claude is drafting {} replacement(s): the drafts tab shows them", groups.len());
        if !not.is_empty() {
            self.msg += &format!(" (not: {})", not.join("; "));
        }
        self.marked.retain(|n| !groups.iter().any(|g| g.contains(n)));
        for g in groups {
            // (A first draft with nothing given takes your saved instructions: `replace::draft`.)
            let extra = if crate::replace::redrafts(g[0]) { extra.clone() } else { String::new() };
            let id = g[0];
            self.draft_under_way(id, batch::replace(g, self.root.clone(), extra));
        }
    }

    /// A draft of Claude's under way (`batch::replace`'s news): drafting from now, not once its
    /// news comes (auto starts no other meanwhile).
    pub(super) fn draft_under_way(&mut self, id: u64, rx: Receiver<(u64, batch::Status)>) {
        self.drafting.insert(id, batch::Status::Preparing);
        self.draft_rx.push(rx);
    }

    /// Groups with Claude's reason for each, if it gave one (else the PRs' titles).
    fn group_notes(&self, groups: &batch::Groups) -> batch::Groups {
        groups
            .iter()
            .map(|(g, why)| {
                let titles: Vec<String> = g.iter().filter_map(|n| self.prs.iter().find(|p| p.number == *n).map(|p| p.title.clone())).collect();
                (g.clone(), if why.is_empty() { titles.join(" / ") } else { why.clone() })
            })
            .collect()
    }

    /// The PRs' worktrees read again (one made or removed, here or by a review), and what's
    /// left unpushed in them (its news: what needs you).
    pub(super) fn worktrees_changed(&mut self) {
        self.local = crate::pr_worktrees().into_iter().map(|(n, dir, b)| (n, (dir, b))).collect();
        self.scan_unpushed();
    }

    /// The replacements, as cards: what they replace, and their size against their base.
    fn load_reps(&mut self) {
        let records = crate::replace::all();
        // A draft's that went through since (from anywhere: its view, `dv replace`): what this
        // list last heard of it (failed) is over.
        for r in &records {
            if self.rep_of.get(&r.id).is_some_and(|old| old.drafted_at != r.drafted_at) && self.drafting.get(&r.id).is_some_and(|s| !s.running()) {
                self.drafting.remove(&r.id);
            }
        }
        self.reps = records.iter().map(|r| rep_card(r, &self.root)).collect();
        self.rep_of = records.into_iter().map(|r| (r.id, r)).collect();
    }

    /// How Claude's drafts of replacements are going.
    fn draft_news(&mut self) {
        let news: Vec<(u64, batch::Status)> = self.draft_rx.iter().flat_map(|rx| rx.try_iter()).collect();
        for (id, s) in news {
            let done = !s.running();
            if done || !self.rep_of.contains_key(&id) {
                self.load_reps(); // its record exists from Preparing on; its drafts once done
            }
            // (Blocked, said as its card says it: not "drafted".)
            match &s {
                batch::Status::Done(took) => {
                    let m = match self.rep_of.get(&id).and_then(|r| r.blocked_note("A A to redraft")) {
                        Some(b) => format!("{}: {b}", crate::replace::label(id)),
                        None => format!("Claude drafted {} ({took}): it's in the drafts tab", crate::replace::label(id)),
                    };
                    self.say(m);
                }
                batch::Status::Failed(e, _) => self.say(format!("Claude's draft of {} failed: {e}", crate::replace::label(id))),
                _ => {}
            }
            self.drafting.insert(id, s);
            self.find_todo(); // drafting: its PRs to the bottom; drafted: the replacement on top
        }
    }

    /// How a replacement's draft stands, for its card, or (`of`) for those of the PRs it
    /// replaces: "claude: drafted" there reads "replacement: drafted" (not a ✓: it reads as
    /// approving).
    fn draft_state(&self, id: u64, of: &str) -> Option<(String, bool)> {
        // (Claude at it from anywhere: what its claim says, a draft's "drafting" or a run's.)
        // (Published: Claude at its PR, as its PR's card says.)
        let at_pr = self.rep_of.get(&id).and_then(|r| r.published).and_then(|p| self.claude_doing(p));
        let (what, ok) = match self.drafting.get(&id) {
            _ if let Some(w) = at_pr.or_else(|| self.running_reps.get(&id).cloned()) => (format!("{w}…"), true),
            Some(batch::Status::Failed(e, _)) => return Some((format!("{of}: draft failed: {}", cut(e.lines().next().unwrap_or(""), 60)), false)),
            Some(s) if s.running() => ("drafting…".into(), true),
            _ => match self.rep_of.get(&id)? {
                r if r.published.is_some() => return Some((format!("{of}: published as #{}", r.published.unwrap_or(0)), true)),
                // (Its last draft refused a tool it needed: what's in the way, said.)
                r if let Some(b) = r.blocked_note("A A to redraft") => (b, false),
                r if !r.drafted() => ("no draft yet".into(), false),
                _ => ("drafted".into(), true),
            },
        };
        Some((format!("{of}: {what}"), ok))
    }

    /// How Claude's reviews are going: each card shows it; one finished counts as reviewed.
    fn batch_news(&mut self) {
        self.draft_news();
        let news: Vec<(u64, batch::Status)> = self.batch_rx.iter().flat_map(|rx| rx.try_iter()).collect();
        let mut worktrees = false;
        // Any news (started, done, failed) moves its item on the todo tab.
        let done = !news.is_empty();
        for (n, s) in news {
            let doing = self.batch_task.get(&n).map_or("reviewing", batch::Task::doing);
            match &s {
                // Claude at it elsewhere: kept as said (auto not starting it again and again),
                // asked again once what held it is over (`batch::held`), or a a.
                batch::Status::Busy(w, _) => self.say(format!("#{n}: not {doing} now: {w}")),
                // Merged or closed meanwhile: so in the list now (not asked again, by auto
                // either), till GitHub's list says.
                batch::Status::Gone(state) => {
                    self.say(format!("#{n}: not {doing}: it's {} now", state.to_lowercase()));
                    self.batch.remove(&n);
                    if let Some(p) = self.prs.iter_mut().find(|p| p.number == n) {
                        p.state = state.clone();
                    }
                    continue;
                }
                batch::Status::Done(took) => {
                    // (Reviewed or not: its review file says, as `watch_reviews` sees it come.)
                    self.new.insert(n);
                    // A description checked: at that head (not again till it moves).
                    if let Some(batch::Task::Describe(_, head)) = self.batch_task.get(&n).cloned() {
                        self.note_described(n, head);
                    }
                    self.say(match doing {
                        "reviewing" => format!("Claude reviewed #{n} ({took}): Enter opens it, in its worktree from the worktrees tab"),
                        d => format!("Claude is done {d} on #{n} ({took})"),
                    });
                }
                batch::Status::Failed(e, _) => {
                    self.say(format!("Claude's {doing} on #{n} failed: {e}{}", if doing == "reviewing" { " (a a asks again)" } else { "" }));
                }
                batch::Status::Reviewing => worktrees = true, // its worktree is ready
                _ => {}
            }
            self.batch.insert(n, s);
        }
        if worktrees || done {
            self.worktrees_changed();
        }
        if done {
            self.find_todo(); // Claude at it, or done (its review, or answers, changed what's waiting)
        }
    }

    /// The PRs with something you haven't seen: anything on GitHub (its update time) or in
    /// Claude's review since you last left it in dv. Of those you've never opened, only the ones
    /// Claude has reviewed (else every PR would be new).
    fn find_new(&mut self) {
        self.new = self
            .prs
            .iter()
            .filter(|p| {
                let claude = crate::claude::review_changed(p.number);
                match crate::claude::looked(p.number) {
                    Some(t) => gh::epoch_secs(&p.updated).is_some_and(|u| u > t) || claude.is_some_and(|c| c > t),
                    None => claude.is_some(),
                }
            })
            .map(|p| p.number)
            .collect();
    }

    /// A key that asks to be pressed again (what it'd do, `ask`, said): whether it was (`armed`
    /// is what the last key armed), else it's armed now.
    /// `key`, asked again for `what` (what it acts on: the PRs, and what's done to them), not
    /// whatever the cursor or marks or the list came to meanwhile; any other key calls it off.
    fn again(&mut self, armed: Option<(char, u64)>, key: char, what: impl std::hash::Hash, ask: impl Into<String>) -> bool {
        use std::hash::Hasher;
        let mut h = std::hash::DefaultHasher::new();
        what.hash(&mut h);
        let key = (key, h.finish());
        if armed == Some(key) {
            return true;
        }
        (self.msg, self.confirm) = (ask.into(), Some(key));
        false
    }

    /// News of Claude's own (auto, what settled, a run done or failed: its card says it too),
    /// said over its own news, not over what you were told or asked (a merge that couldn't
    /// start, say).
    pub(super) fn say(&mut self, m: String) {
        if self.confirm.is_none() && (self.msg.is_empty() || self.msg == self.said) {
            self.msg.clone_from(&m);
            self.said = m;
        }
    }

    /// The selected card's number, and whether it's a replacement's draft.
    fn selected(&self) -> Option<(u64, bool)> {
        self.card_key(self.nav.sel)
    }

    /// Card `i`'s (as shown): its number, and whether it's a replacement's draft.
    fn card_key(&self, i: usize) -> Option<(u64, bool)> {
        self.shown_cards().get(i).map(|c| self.key_of(c))
    }

    fn key_of(&self, (card, it): &(&Listed, Option<&crate::todo::Item>)) -> (u64, bool) {
        (card.number, self.nav.tab == Tab::Replacements || it.is_some_and(|it| it.is_rep()))
    }

    /// `f`, the cursor kept on the card it was on, wherever it is after (as the event loop does
    /// for what comes in: a sort, here). Gone: it stays where it was.
    pub(super) fn keeping_sel(&mut self, f: impl FnOnce(&mut Self)) {
        let keep = self.selected();
        f(self);
        self.select_card(keep);
    }

    /// The cursor on card `k` (`selected`'s), where it's shown now; not shown, left as it is.
    pub(super) fn select_card(&mut self, k: Option<(u64, bool)>) {
        let Some(k) = k else { return };
        if let Some(i) = self.shown_cards().iter().position(|c| self.key_of(c) == k) {
            self.nav.sel = i;
        }
    }

    /// The selected todo item (the todo tab's, as shown: filtered).
    pub(super) fn selected_item(&self) -> Option<crate::todo::Item> {
        self.shown_cards().get(self.nav.sel).and_then(|(_, it)| it.cloned())
    }

    /// The selected card's PR, for what's done to a PR on GitHub (not a draft replacement's:
    /// said so).
    fn selected_pr(&mut self) -> Option<u64> {
        let Some(p) = self.card_pr() else {
            if self.selected().is_some() {
                self.msg = "a draft replacement, not on GitHub: Enter opens it, D D on the drafts tab removes it".into();
            }
            return None;
        };
        if !self.acts_on(p) {
            return (self.msg = format!("#{p} isn't open (or not looked up yet)"), None).1;
        }
        Some(p)
    }

    /// The marked PRs that are acted on (`acts_on`), and what's said of those that aren't
    /// (kept marked), for the ask to say.
    pub(super) fn marked_open(&self) -> (Vec<u64>, String) {
        let (open, not): (Vec<u64>, Vec<u64>) = self.marked.iter().copied().partition(|&n| self.acts_on(n));
        let not: Vec<String> = not.iter().map(|n| format!("#{n}")).collect();
        (open, if not.is_empty() { String::new() } else { format!(" ({} not open, or not looked up yet: kept marked)", not.join(", ")) })
    }

    /// Whether what's done to a PR (`a a`, `b b`, `M M`, marks…) is for PR `n`: listed, and
    /// open (not merged or closed, kept for its worktree or a mark; nor still being looked up).
    pub(super) fn acts_on(&self, n: u64) -> bool {
        self.prs.iter().any(|x| x.number == n && x.open())
    }

    /// The selected card's PR: its own, or a replacement's once published.
    fn card_pr(&self) -> Option<u64> {
        match self.selected()? {
            (n, true) => self.rep_of.get(&n).and_then(|r| r.published),
            (n, false) => Some(n),
        }
    }

    /// Whether PR `p`'s author has gone quiet for `stalled_days` or more: a review or a
    /// maintainer's comment left unanswered (nothing of theirs since: no push, no comment, no
    /// reply), or a draft of theirs left (nothing of theirs at all: it's no one else's to move
    /// on, nor anyone's commit since). How long (a draft: since anyone was at work on it,
    /// feedback waiting or not; else since what's waiting), and what's waiting: for how many
    /// days, whose, a review or not (none: a draft left). Not yours (you'd know), nor one waiting
    /// on reviews (they had the last word, ready for them); a bot's isn't one to ask, nor a
    /// deleted account, ghost.
    pub(super) fn stalled(&self, p: &Listed) -> Option<(i64, Option<(i64, String, bool)>)> {
        let e = self.extra.get(&p.number)?;
        let age = |at: i64| (crate::claude::now_secs() - at) / 86400;
        // (What's waiting, said for itself once it's stalled it: a draft's quiet, else.)
        let waiting = e.unanswered.as_ref().map(|(at, who, review)| (age(*at), who.clone(), *review)).filter(|w| w.0 >= self.stalled_days);
        let at = match (&e.unanswered, p.draft) {
            (_, true) => e.active.max(crate::gh::epoch_secs(&p.created).unwrap_or(0)),
            (Some((at, ..)), false) => *at,
            (None, false) => return None,
        };
        let days = age(at);
        (p.author != self.me && !p.bot && p.author != "ghost" && days >= self.stalled_days).then_some((days, waiting))
    }

    /// `H` on a stalled PR: your editor on a note asking its author whether they need help,
    /// posted on the PR when you save (nothing: not posted).
    fn nudge(&mut self, term: &mut DefaultTerminal, n: u64) {
        let Some(p) = self.prs.iter().find(|p| p.number == n) else { return };
        let Some((days, waiting)) = self.stalled(p) else { return };
        let what = match waiting {
            Some((waited, who, review)) => {
                let what = if review { "review" } else { "comment" };
                let whose = if who == self.me { format!("my {what}") } else { format!("@{who}'s {what}") };
                format!("{whose} has been waiting for {waited} days")
            }
            None => format!("it's been quiet for {days} days"),
        };
        let draft = format!(
            "Hi @{}, checking in on this one: {what}. Are you still working on it? \
             If you're stuck or short on time, let us know: we're happy to help, or to take it over from here.",
            p.author
        );
        let Some(body) = self.edit_text(term, &format!("a comment asking #{n}'s author if they need help (posted when you save)"), &draft, false) else { return };
        self.msg = match crate::gh::gh(&["pr", "comment", &n.to_string(), "--body", &body]) {
            Ok(_) => format!("asked #{n}'s author whether they need help"),
            Err(e) => format!("not posted: {e:#}"),
        };
    }

    fn shown(&self) -> Vec<&Listed> {
        self.shown_cards().into_iter().map(|(card, _)| card).collect()
    }

    /// The tab's PRs matching every filter term, in the chosen order: the cards shown, each with
    /// its todo item on the todo tab (which says whether it's a
    /// replacement's draft, whose number is the PR it replaces': not that PR, for what's done).
    fn shown_cards(&self) -> Vec<(&Listed, Option<&crate::todo::Item>)> {
        let in_tab = |p: &&Listed| match self.nav.tab {
            Tab::Worktrees => self.local.contains_key(&p.number),
            Tab::CanClose => p.open() && self.closable.contains_key(&p.number),
            Tab::Stalled => p.open() && self.stalled(p).is_some(),
            _ => p.open(),
        };
        let all: Vec<(&Listed, Option<&crate::todo::Item>)> = match self.nav.tab {
            Tab::Replacements => self.reps.iter().map(|r| (r, None)).collect(),
            Tab::Done => self.done.iter().flatten().map(|p| (p, None)).collect(),
            Tab::Todo => self.todo_shown().into_iter().map(|(card, it)| (card, Some(it))).collect(),
            _ => self.prs.iter().filter(in_tab).map(|p| (p, None)).collect(),
        };
        let mut prs: Vec<(&Listed, Option<&crate::todo::Item>)> = all.into_iter().filter(|p| self.nav.query.split_whitespace().all(|t| term(p.0, t))).collect();
        // (The todo: in the order of what needs you most; done: most recently updated first.)
        if self.nav.tab.own_order() {
            return prs;
        }
        prs.sort_by(|(a, _), (b, _)| {
            let o = match self.order {
                Order::Updated => b.updated.cmp(&a.updated), // ISO times sort as text
                Order::Created => b.created.cmp(&a.created),
                Order::Number => b.number.cmp(&a.number),
                Order::Size => (b.additions + b.deletions).cmp(&(a.additions + a.deletions)),
            };
            if self.rev { o.reverse() } else { o }
        });
        prs
    }

    /// Change the order, keeping the selected PR selected.
    fn sort(&mut self, order: Order, rev: bool) {
        self.keeping_sel(|l| (l.order, l.rev) = (order, rev));
    }

}

enum Do {
    Quit,
    /// `I I`: the issues.
    Issues,
    /// `N N`: Claude drafts a new PR.
    NewPr,
    Open(u64),
    Refresh,
    /// Remove this PR's worktree.
    Remove(u64),
    /// Have Claude review these PRs, in the background.
    Review(Vec<u64>),
    /// Have Claude draft one replacement for these PRs, in the background.
    Replace(Vec<u64>),
    /// Remove this replacement (its worktree and record).
    RemoveReplacement(u64),
    /// Merge this PR with github-merge.py.
    Merge(u64),
    /// Ask this PR's author for a rebase.
    AskRebase(u64),
    /// Defer this todo item (its key) until something happens, written in your editor.
    DeferUntil(String),
    /// Ask PR N's author whether they need help (your editor first, then posted).
    Nudge(u64),
    /// Post on this PR what it's deferred until, for everyone (and their dv) to see.
    PostWait(u64, String),
}

#[derive(Clone, Copy, Debug, PartialEq, Default)]
enum Tab {
    /// What needs you, ranked.
    Todo,
    #[default]
    Open,
    /// What Claude's reviews would close: the premise is wrong, a competing PR is better.
    CanClose,
    /// Where the author's gone quiet for a while (`dv.stalledDays`): a review or a maintainer's
    /// comment unanswered, or a draft left; to ask whether they need help.
    Stalled,
    Worktrees,
    Replacements,
    /// Merged and closed PRs, to read: no todo, auto, marks or worktrees.
    Done,
}

impl Tab {
    /// Its cards in an order of their own (the todo: what needs you most; done: most recently
    /// updated first), not `o`'s.
    fn own_order(self) -> bool {
        matches!(self, Tab::Todo | Tab::Done)
    }
}

impl Tabs for Tab {
    fn next(self) -> Tab {
        match self {
            Tab::Todo => Tab::Open,
            Tab::Open => Tab::CanClose,
            Tab::CanClose => Tab::Stalled,
            Tab::Stalled => Tab::Worktrees,
            Tab::Worktrees => Tab::Replacements,
            Tab::Replacements => Tab::Done,
            Tab::Done => Tab::Todo,
        }
    }

    fn prev(self) -> Tab {
        self.next().next().next().next().next().next()
    }
}

#[derive(Clone, Copy, Default)]
enum Order {
    Updated,
    #[default]
    Created,
    Number,
    Size,
}

impl Order {
    fn next(self) -> Order {
        match self {
            Order::Updated => Order::Created,
            Order::Created => Order::Number,
            Order::Number => Order::Size,
            Order::Size => Order::Updated,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Order::Updated => "updated",
            Order::Created => "created",
            Order::Number => "number",
            Order::Size => "size",
        }
    }
}

/// The values dv list's keyed filter terms take (`is:` on the done tab: merged, closed).
const IS: &[&str] = &["draft", "merged", "closed"];
const REVIEW: &[&str] = &["approved", "changes", "required", "none"];
const CI: &[&str] = &["pass", "fail", "pending", "none"];

/// `v`, a filter term's value as typed (its start, any case), as those of `values` it starts
/// (`ci:p`: pass or pending); none, nothing it could be. The one rule for the matching and for saying what's unknown.
pub(super) fn resolve<'a>(v: &str, values: &[&'a str]) -> Vec<&'a str> {
    let v = v.to_lowercase();
    values.iter().filter(|a| !v.is_empty() && a.starts_with(&v)).copied().collect()
}

/// One filter term, GitHub-search style: `author:` `label:` `base:` `branch:` (substring),
/// `is:draft`, `review:approved|changes|required|none`, `ci:pass|fail|pending|none`, else text
/// in the number, title, author, branch or labels. `-` negates. Smart case.
fn term(p: &Listed, t: &str) -> bool {
    let labels = || p.labels.iter().map(|l| l.0.as_str()).collect::<Vec<_>>().join(" ");
    filter_term(
        t,
        |k, v, has| {
            Some(match k {
                "author" => has(&p.author, v),
                "label" => p.labels.iter().any(|l| has(&l.0, v)),
                "base" => has(&p.base, v),
                "branch" => has(&p.branch, v),
                // (A value as typed resolved to the one it starts, any case: `Nav::unknown` says
                // what resolves to none.)
                "is" => resolve(v, IS).into_iter().any(|v| match v {
                    "draft" => p.draft,
                    "merged" => p.state == "MERGED",
                    _ => !p.open(),
                }),
                "review" => resolve(v, REVIEW).into_iter().any(|v| match p.decision.as_str() {
                    "APPROVED" => v == "approved",
                    "CHANGES_REQUESTED" => v == "changes",
                    "REVIEW_REQUIRED" => v == "required",
                    _ => v == "none",
                }),
                // Unknown until the checks arrive; then a PR can match several (fail and pending).
                "ci" => resolve(v, CI).into_iter().any(|v| match p.checks {
                    Some((0, 0, 0)) | None => v == "none",
                    Some((pass, fail, pending)) => (v == "pass" && pass > 0 && fail == 0 && pending == 0) || (v == "fail" && fail > 0) || (v == "pending" && pending > 0),
                }),
                _ => return None,
            })
        },
        // (A new PR's card says "new 3": that too.)
        || format!("#{} {} @{} {} {} {}", p.number, p.title, p.author, p.branch, labels(), crate::replace::shown(p.number)),
    )
}

/// One filter term, GitHub-search style, for dv list's and dv issues' `/`: `key:value` as
/// `keyed` says (`None`: not a key it knows, so text), else text in `hay`; `-` negates (a lone
/// `-` is text). Smart case: lowercase matches either case. `keyed` gets the key, the value, and
/// `has(field, value)`, the same substring rule.
pub(super) fn filter_term(t: &str, keyed: impl Fn(&str, &str, &dyn Fn(&str, &str) -> bool) -> Option<bool>, hay: impl FnOnce() -> String) -> bool {
    let (neg, t) = match t.strip_prefix('-') {
        Some(rest) if !rest.is_empty() => (true, rest),
        _ => (false, t),
    };
    // (Smart case by the value: a key's own case doesn't count.)
    let has = |field: &str, v: &str| if v.chars().any(char::is_uppercase) { field.contains(v) } else { field.to_lowercase().contains(v) };
    // (A key in any case: `Label:bug`.)
    // (`#12` or `12` is that number, not #120's start, as Enter opens it.)
    let digits = t.trim_start_matches('#');
    let number = !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit());
    let hit = match number {
        true => hay().split_whitespace().next().and_then(|w| w.strip_prefix('#')) == Some(digits), // (its own: hay's first)
        false => t.split_once(':').and_then(|(k, v)| keyed(&k.to_lowercase(), v, &has)).unwrap_or_else(|| has(&hay(), t)),
    };
    hit != neg
}

/// Your editor on `prefill` (kept as is if you leave it), from a list: in zellij a pane beside
/// it; elsewhere it takes the terminal, given back after. `None`: cancelled (`:cq`).
pub(super) fn edit(term: &mut DefaultTerminal, what: &str, prefill: &str, allow_empty: bool, untouched_ok: bool) -> Result<Option<String>> {
    let in_pane = crate::view::in_zellij();
    if !in_pane {
        crate::view::restore_terminal();
    }
    let text = crate::view::compose_with(what, allow_empty, prefill, untouched_ok);
    if !in_pane {
        *term = crate::view::init_terminal();
    }
    text
}

/// Your instructions to Claude for `kind` of task, in your editor, starting from the last ones
/// (kept, if left as they are).
pub(super) fn instructions(term: &mut DefaultTerminal, kind: &str, what: &str) -> Result<Option<String>> {
    let last = crate::claude::instructions(kind);
    let extra = edit(term, what, last.trim(), true, true)?;
    if let Some(e) = &extra {
        _ = crate::claude::save_instructions(kind, e);
    }
    Ok(extra)
}

/// What the editor gave, with `msg` saying why there's nothing (cancelled, or what failed).
pub(super) fn said(text: Result<Option<String>>, msg: &mut String) -> Option<String> {
    match text {
        Ok(Some(t)) => Some(t),
        Ok(None) => (*msg = "cancelled".into(), None).1,
        Err(e) => (*msg = format!("{e:#}"), None).1,
    }
}

/// A new PR doing `task` (what you wrote), for Claude to draft in the background: its id, and
/// the news of its draft.
pub(super) fn start_new_pr(task: &str, root: &std::path::Path) -> Result<(u64, Receiver<(u64, batch::Status)>)> {
    let id = crate::replace::create_new(task, root)?;
    Ok((id, batch::replace(vec![id], root.to_path_buf(), String::new())))
}
