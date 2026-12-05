//! What to do with one ref, given both sides and what was in sync last time.
//! Pure: the engine feeds it shas and an ancestry check.

use crate::db::Direction;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Github,
    Hive,
}

impl Side {
    pub fn other(self) -> Side {
        match self {
            Side::Github => Side::Hive,
            Side::Hive => Side::Github,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Side::Github => "github",
            Side::Hive => "hive",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Both sides agree (or the ref is gone from both).
    InSync,
    /// Nothing to do this run, sides differ for a reason we leave alone
    /// (a one-way target's own ref we never created).
    Leave,
    /// Set `to`'s ref to `sha`. `expect` is `to`'s current sha, for --force-with-lease.
    Push { to: Side, sha: String, expect: Option<String>, force: bool },
    Delete { on: Side, expect: String },
    Conflict(&'static str),
}

pub struct Input<'a> {
    pub is_tag: bool,
    pub github: Option<&'a str>,
    pub hive: Option<&'a str>,
    /// The sha both sides had after the last successful sync.
    pub synced: Option<&'a str>,
    pub direction: Direction,
    pub force: bool,
}

/// `ancestor(a, b)`: is commit `a` an ancestor of (or equal to) `b`?
pub fn decide(i: &Input, ancestor: &mut dyn FnMut(&str, &str) -> bool) -> Action {
    match i.direction {
        Direction::GithubToHive => one_way(i, Side::Github, i.github, i.hive, ancestor),
        Direction::HiveToGithub => one_way(i, Side::Hive, i.hive, i.github, ancestor),
        Direction::Both => both(i, ancestor),
    }
}

fn one_way(
    i: &Input,
    src_side: Side,
    src: Option<&str>,
    dst: Option<&str>,
    ancestor: &mut dyn FnMut(&str, &str) -> bool,
) -> Action {
    let to = src_side.other();
    match (src, dst) {
        (None, None) => Action::InSync,
        (Some(s), Some(d)) if s == d => Action::InSync,
        (Some(s), None) => Action::Push { to, sha: s.into(), expect: None, force: false },
        // Gone from the source: delete it on the target only if we put it there,
        // and (unless forced) only if nobody moved it on the target since.
        (None, Some(d)) => match i.synced {
            None => Action::Leave,
            Some(s) if s == d || i.force => Action::Delete { on: to, expect: d.into() },
            Some(_) => Action::Conflict("deleted on the source, moved on the target"),
        },
        (Some(s), Some(d)) => {
            if !i.is_tag && ancestor(d, s) {
                Action::Push { to, sha: s.into(), expect: Some(d.into()), force: false }
            } else if i.force {
                Action::Push { to, sha: s.into(), expect: Some(d.into()), force: true }
            } else if i.is_tag {
                Action::Conflict("tag differs between the sides")
            } else {
                Action::Conflict("target has commits the source doesn't")
            }
        }
    }
}

fn both(i: &Input, ancestor: &mut dyn FnMut(&str, &str) -> bool) -> Action {
    match (i.github, i.hive) {
        (None, None) => Action::InSync,
        (Some(g), Some(h)) if g == h => Action::InSync,
        (Some(g), None) => present_on_one(Side::Github, g, i.synced),
        (None, Some(h)) => present_on_one(Side::Hive, h, i.synced),
        (Some(_), Some(_)) if i.is_tag => Action::Conflict("tag differs between the sides"),
        (Some(g), Some(h)) => {
            if ancestor(h, g) {
                Action::Push { to: Side::Hive, sha: g.into(), expect: Some(h.into()), force: false }
            } else if ancestor(g, h) {
                Action::Push { to: Side::Github, sha: h.into(), expect: Some(g.into()), force: false }
            } else {
                Action::Conflict("both sides have new commits")
            }
        }
    }
}

/// A ref on one side only: deleted on the other if it was in sync and this
/// side hasn't moved since, else (new, or moved since) copied over.
fn present_on_one(side: Side, sha: &str, synced: Option<&str>) -> Action {
    if synced == Some(sha) {
        Action::Delete { on: side, expect: sha.into() }
    } else {
        Action::Push { to: side.other(), sha: sha.into(), expect: None, force: false }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // history: a <- b <- c on one line, x diverges from a
    fn anc(a: &str, b: &str) -> bool {
        let line = ["a", "b", "c"];
        a == b || matches!((line.iter().position(|x| *x == a), line.iter().position(|x| *x == b)), (Some(i), Some(j)) if i <= j)
            || (a == "a" && b == "x")
    }

    fn run(dir: Direction, force: bool, tag: bool, g: Option<&str>, h: Option<&str>, s: Option<&str>) -> Action {
        decide(&Input { is_tag: tag, github: g, hive: h, synced: s, direction: dir, force }, &mut |a, b| anc(a, b))
    }

    fn push(to: Side, sha: &str, expect: Option<&str>, force: bool) -> Action {
        Action::Push { to, sha: sha.into(), expect: expect.map(Into::into), force }
    }

    #[test]
    fn both_fast_forwards_either_way() {
        use Direction::Both;
        assert_eq!(run(Both, false, false, Some("c"), Some("c"), None), Action::InSync);
        assert_eq!(run(Both, false, false, Some("c"), Some("a"), Some("a")), push(Side::Hive, "c", Some("a"), false));
        assert_eq!(run(Both, false, false, Some("a"), Some("c"), Some("a")), push(Side::Github, "c", Some("a"), false));
        assert_eq!(run(Both, false, false, Some("c"), Some("x"), Some("a")), Action::Conflict("both sides have new commits"));
    }

    #[test]
    fn both_new_refs_and_deletions() {
        use Direction::Both;
        // new on github: copy
        assert_eq!(run(Both, false, false, Some("c"), None, None), push(Side::Hive, "c", None, false));
        // deleted on hive after being in sync, github unchanged: delete on github
        assert_eq!(run(Both, false, false, Some("c"), None, Some("c")), Action::Delete { on: Side::Github, expect: "c".into() });
        // deleted on hive but github moved since: keep github's, copy it back
        assert_eq!(run(Both, false, false, Some("c"), None, Some("b")), push(Side::Hive, "c", None, false));
        assert_eq!(run(Both, false, false, None, Some("b"), Some("b")), Action::Delete { on: Side::Hive, expect: "b".into() });
    }

    #[test]
    fn tags_never_move() {
        assert_eq!(run(Direction::Both, false, true, Some("t1"), Some("t2"), None), Action::Conflict("tag differs between the sides"));
        assert_eq!(run(Direction::GithubToHive, false, true, Some("t1"), Some("t2"), None), Action::Conflict("tag differs between the sides"));
        assert_eq!(run(Direction::GithubToHive, false, true, Some("t1"), None, None), push(Side::Hive, "t1", None, false));
        // a forced one-way mirror does move them
        assert_eq!(run(Direction::GithubToHive, true, true, Some("t1"), Some("t2"), None), push(Side::Hive, "t1", Some("t2"), true));
    }

    #[test]
    fn one_way() {
        use Direction::{GithubToHive, HiveToGithub};
        assert_eq!(run(GithubToHive, false, false, Some("c"), Some("a"), None), push(Side::Hive, "c", Some("a"), false));
        // target ahead or diverged: conflict unless forced
        assert_eq!(run(GithubToHive, false, false, Some("a"), Some("c"), None), Action::Conflict("target has commits the source doesn't"));
        assert_eq!(run(GithubToHive, true, false, Some("c"), Some("x"), None), push(Side::Hive, "c", Some("x"), true));
        // the source's changes never flow back
        assert_eq!(run(HiveToGithub, false, false, Some("c"), Some("a"), None), Action::Conflict("target has commits the source doesn't"));
        // deletion: only of refs we mirrored
        assert_eq!(run(GithubToHive, false, false, None, Some("c"), Some("c")), Action::Delete { on: Side::Hive, expect: "c".into() });
        assert_eq!(run(GithubToHive, false, false, None, Some("c"), None), Action::Leave);
        assert_eq!(run(GithubToHive, false, false, None, Some("c"), Some("b")), Action::Conflict("deleted on the source, moved on the target"));
        assert_eq!(run(GithubToHive, true, false, None, Some("c"), Some("b")), Action::Delete { on: Side::Hive, expect: "c".into() });
    }
}
