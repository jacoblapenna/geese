//! What a service may do, as the user signed it, and the decision a
//! service peer makes from it before it runs anything.
//!
//! The user keeps one repo for each service, written by a key only the
//! user's peer holds. The service peer follows it and keeps a copy. Three
//! things live there or answer to it:
//!
//! | Record | What it is | Whose repo |
//! | --- | --- | --- |
//! | [`Rules`] | which callers may ask, and what each tool needs | the user's, for that service |
//! | [`Approval`] | the user's yes or no to one exact call | the user's, for that service |
//! | [`Refusal`] | a call the service peer would not run, and why | the service peer's |
//!
//! [`decide`] is the whole of the decision, and it starts from no:
//!
//! - With no rules a service peer runs nothing. Deleting the rules is how
//!   a service is stopped, and so is cutting the tunnel it reads them over.
//! - A tool runs unasked only if the user said `allow` for it by name. A
//!   tool the rules do not name needs the user's approval or is blocked,
//!   as the rules say; it is never allowed. A tool a server adds later is
//!   one the user has not seen.
//! - An approval names one call by address and hash. It cannot be used
//!   for another call, or for that call changed.
//! - Rules go stale. A service peer acts only while the user's last commit
//!   to that repo is recent enough, so a user who stops showing up stops
//!   the service.
//!
//! What an MCP server says about its own tools, a "read-only" hint
//! included, plays no part here. It is the server's claim.

use std::collections::HashSet;

use fastatp::lexicon::{Lexicon, LexiconObject};

use crate::records::{Call, Record, Ref};

/// A tool runs with no approval.
pub const MODE_ALLOW: &str = "allow";
/// Each call of a tool needs the user's signed approval.
pub const MODE_ASK: &str = "ask";
/// A tool never runs.
pub const MODE_BLOCK: &str = "block";

/// The record key of a service's rules: there is one.
pub const RULES_KEY: &str = "self";

/// What one tool needs before it runs.
#[derive(LexiconObject, Debug, Clone, PartialEq, Eq)]
pub struct ToolRule {
    /// The tool's own name, as its service knows it.
    #[lexicon(min_length = 1, max_length = 256)]
    pub name: String,
    /// `allow`, `ask` or `block`.
    #[lexicon(known_values("allow", "ask", "block"))]
    pub mode: String,
}

/// A repo whose calls a service may honour.
#[derive(LexiconObject, Debug, Clone, PartialEq, Eq)]
pub struct Caller {
    /// The repo's DID.
    #[lexicon(format = "did")]
    pub repo: String,
}

impl Caller {
    /// The caller that is this repo.
    #[must_use]
    pub fn of(repo: impl Into<String>) -> Caller {
        Caller { repo: repo.into() }
    }
}

/// The user, in the repo they keep for one service: what that service may
/// do, and for whom.
///
/// This record is the delegation. Nobody is handed a key: the user names
/// the repos whose calls the service may honour, and replacing or
/// dismissing an assistant is an edit here.
#[derive(Lexicon, Debug, Clone, PartialEq, Eq)]
#[lexicon(nsid = "here.geese.rules", key = "literal:self")]
pub struct Rules {
    /// The service peer these rules are for.
    #[lexicon(format = "did")]
    pub service: String,
    /// The repos whose calls the service may honour.
    pub callers: Vec<Caller>,
    /// What each named tool needs.
    pub tools: Vec<ToolRule>,
    /// What a tool not named above needs: `ask` or `block`. Never `allow`.
    #[lexicon(known_values("ask", "block"))]
    pub otherwise: String,
    /// How long the service may act after the user's last commit to this
    /// repo, in seconds. Zero stops the service. Left out, the rules never
    /// go stale.
    #[lexicon(rename = "freshForSeconds", minimum = 0)]
    pub fresh_for_seconds: Option<i64>,
    /// When the user wrote this.
    #[lexicon(rename = "createdAt", format = "datetime")]
    pub created_at: String,
}

impl Rules {
    /// What the tool of this name needs: `allow`, `ask` or `block`.
    ///
    /// It never answers `allow` for a tool the rules do not name, and it
    /// answers `block` for a mode it does not know, whatever the record
    /// says: rules that skipped [`Record::check`] still cannot open a door.
    #[must_use]
    pub fn mode(&self, tool: &str) -> &'static str {
        let named = self.tools.iter().find(|rule| rule.name == tool);
        match named.map(|rule| rule.mode.as_str()) {
            Some(MODE_ALLOW) => MODE_ALLOW,
            Some(MODE_ASK) => MODE_ASK,
            None if self.otherwise == MODE_ASK => MODE_ASK,
            _ => MODE_BLOCK,
        }
    }
}

impl Record for Rules {
    fn check(&self) -> Result<(), String> {
        if ![MODE_ASK, MODE_BLOCK].contains(&self.otherwise.as_str()) {
            return Err(format!(
                "`otherwise` is {:?}: a tool the rules do not name is asked about or blocked, \
                 never allowed",
                self.otherwise
            ));
        }
        let mut names = HashSet::new();
        for rule in &self.tools {
            if ![MODE_ALLOW, MODE_ASK, MODE_BLOCK].contains(&rule.mode.as_str()) {
                return Err(format!(
                    "the mode of {:?} is {:?}, not allow, ask or block",
                    rule.name, rule.mode
                ));
            }
            if !names.insert(rule.name.as_str()) {
                return Err(format!("two rules name the tool {:?}", rule.name));
            }
        }
        let mut callers = HashSet::new();
        for caller in &self.callers {
            if !callers.insert(caller.repo.as_str()) {
                return Err(format!("the caller {} is named twice", caller.repo));
            }
        }
        Ok(())
    }
}

/// The user, in the repo they keep for one service: yes or no to one call.
///
/// It is kept under a key made from the call's address and hash
/// ([`Approval::key`]), so there is one answer to a call and a service
/// peer finds it without searching.
#[derive(Lexicon, Debug, Clone, PartialEq, Eq)]
#[lexicon(nsid = "here.geese.approval", key = "any")]
pub struct Approval {
    /// The exact call this answers.
    pub call: Ref,
    /// Whether the user said yes.
    pub approved: bool,
    /// When the user answered.
    #[lexicon(rename = "createdAt", format = "datetime")]
    pub created_at: String,
}

impl Approval {
    /// The record key the answer to this call is kept under: a hash of
    /// the call's address and its own hash together. Two calls with the
    /// same bytes in two places are two calls, and get two answers.
    #[must_use]
    pub fn key(call: &Ref) -> String {
        call.key()
    }
}

impl Record for Approval {
    fn check(&self) -> Result<(), String> {
        if self.call.collection() == Call::NSID {
            return Ok(());
        }
        Err(format!(
            "`call` must name a {}, not {}",
            Call::NSID,
            self.call.uri
        ))
    }
}

/// Why a service peer did not run a call, or has no answer to give for
/// one it ran.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    /// The service peer holds no rules for itself.
    NoRules,
    /// The rules it holds are for another service.
    OtherService,
    /// The call is in a repo the rules do not name.
    Caller,
    /// The call is for a tool record the service peer does not hold now.
    ToolChanged,
    /// The rules block the tool.
    Blocked,
    /// The user said no to this call.
    Denied,
    /// The user's last commit is older than the rules allow.
    Stale,
    /// The call was allowed and the service gave no answer that can be
    /// kept: it refused, it stopped, or what it said is not a result.
    Failed,
    /// The service peer stopped while the call was with the service.
    Interrupted,
}

impl Reason {
    /// Every reason there is.
    pub const ALL: [Reason; 9] = [
        Reason::NoRules,
        Reason::OtherService,
        Reason::Caller,
        Reason::ToolChanged,
        Reason::Blocked,
        Reason::Denied,
        Reason::Stale,
        Reason::Failed,
        Reason::Interrupted,
    ];

    /// The reason as a refusal record says it.
    #[must_use]
    pub fn code(self) -> &'static str {
        match self {
            Reason::NoRules => "no-rules",
            Reason::OtherService => "other-service",
            Reason::Caller => "caller",
            Reason::ToolChanged => "tool-changed",
            Reason::Blocked => "blocked",
            Reason::Denied => "denied",
            Reason::Stale => "stale",
            Reason::Failed => "failed",
            Reason::Interrupted => "interrupted",
        }
    }

    /// The reason, for a person.
    #[must_use]
    pub fn says(self) -> &'static str {
        match self {
            Reason::NoRules => "this service has no rules from its user, so it runs nothing",
            Reason::OtherService => "the rules this service holds are for another service",
            Reason::Caller => "the rules do not let this caller ask this service for work",
            Reason::ToolChanged => {
                "the call is for a tool this service does not offer, or has changed since"
            }
            Reason::Blocked => "the rules block this tool",
            Reason::Denied => "the user said no to this call",
            Reason::Stale => "the user has not been seen for longer than the rules allow",
            Reason::Failed => {
                "the call was allowed, and the service gave no answer that can be kept. It may \
                 have run"
            }
            Reason::Interrupted => {
                "this service peer stopped while the call was with the service, so it is not \
                 known whether it ran. It is not run again"
            }
        }
    }
}

/// A service peer, in its own repo: a call it has no result for, and why.
///
/// Every call ends in a record. One the service answered ends in a
/// result, and any other ends here, so the assistant is never left
/// waiting on a call nobody will answer. Most refusals are of a call that
/// never reached the service. Two are not: `failed` and `interrupted` say
/// the call was allowed and may have run, and are written so that it is
/// never run a second time.
///
/// Like a result, it is kept under the key of the call it answers
/// ([`Ref::key`]).
#[derive(Lexicon, Debug, Clone, PartialEq, Eq)]
#[lexicon(nsid = "here.geese.refusal", key = "any")]
pub struct Refusal {
    /// The call that was refused.
    pub call: Ref,
    /// Why, as one of the codes of [`Reason`].
    #[lexicon(known_values(
        "no-rules",
        "other-service",
        "caller",
        "tool-changed",
        "blocked",
        "denied",
        "stale",
        "failed",
        "interrupted"
    ))]
    pub reason: String,
    /// Why, for a person.
    #[lexicon(max_graphemes = 1000)]
    pub detail: String,
    /// When the service peer refused.
    #[lexicon(rename = "createdAt", format = "datetime")]
    pub created_at: String,
}

impl Refusal {
    /// The refusal of `call` for `reason`.
    #[must_use]
    pub fn of(call: Ref, reason: Reason, created_at: String) -> Refusal {
        Refusal {
            call,
            reason: reason.code().to_owned(),
            detail: reason.says().to_owned(),
            created_at,
        }
    }
}

impl Refusal {
    /// The refusal of a `call` that was allowed and has no result, with
    /// what went wrong in the words of whoever found it.
    #[must_use]
    pub fn failed(call: Ref, wrong: &str, created_at: String) -> Refusal {
        let mut refusal = Refusal::of(call, Reason::Failed, created_at);
        // a character is at least one grapheme, so this fits the lexicon
        let room = DETAIL_MAX - refusal.detail.chars().count() - 2;
        let wrong: String = wrong.chars().take(room).collect();
        refusal.detail = format!("{}: {wrong}", refusal.detail);
        refusal
    }
}

/// The most a refusal's detail holds, in graphemes.
const DETAIL_MAX: usize = 1000;

impl Record for Refusal {
    fn check(&self) -> Result<(), String> {
        if self.call.collection() != Call::NSID {
            return Err(format!(
                "`call` must name a {}, not {}",
                Call::NSID,
                self.call.uri
            ));
        }
        if !Reason::ALL
            .iter()
            .any(|reason| reason.code() == self.reason)
        {
            return Err(format!("`reason` is {:?}, not a known reason", self.reason));
        }
        Ok(())
    }
}

/// The call a service peer is asked to run, and what the service peer
/// itself knows.
#[derive(Debug, Clone, Copy)]
pub struct Asked<'a> {
    /// Where the call is, and its hash.
    pub named: &'a Ref,
    /// The call.
    pub call: &'a Call,
    /// This service peer's own DID.
    pub service: &'a str,
    /// The hash of the tool record this service peer holds now under the
    /// name the call gives, if it holds one.
    pub held_tool: Option<&'a str>,
}

/// What the user's repo for this service says, as the service peer holds
/// it now.
#[derive(Debug, Clone, Copy)]
pub struct Standing<'a> {
    /// The rules, if there are any.
    pub rules: Option<&'a Rules>,
    /// The user's answer kept under this call's key, if there is one.
    pub approval: Option<&'a Approval>,
    /// When the user last committed to that repo, in microseconds since
    /// 1970, if the service peer has seen a commit.
    pub last_commit_micros: Option<i64>,
    /// Now, in microseconds since 1970.
    pub now_micros: i64,
}

/// What a service peer does with a call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// Run it.
    Run,
    /// Do nothing yet: the user has not answered.
    AwaitApproval,
    /// Do not run it, and say so in a [`Refusal`].
    Refuse(Reason),
}

/// Decide what to do with one call. The answer is no until every check
/// says otherwise.
#[must_use]
pub fn decide(asked: Asked<'_>, standing: Standing<'_>) -> Decision {
    let Some(rules) = standing.rules else {
        return Decision::Refuse(Reason::NoRules);
    };
    if rules.service != asked.service {
        return Decision::Refuse(Reason::OtherService);
    }
    if !rules
        .callers
        .iter()
        .any(|caller| caller.repo == asked.named.did())
    {
        return Decision::Refuse(Reason::Caller);
    }
    // the tool the model was shown and the user is asked about is the one
    // pinned by hash; if the service's tool is no longer that, nobody
    // agreed to what would run
    let tool = &asked.call.tool;
    if tool.did() != asked.service || asked.held_tool != Some(tool.cid.as_str()) {
        return Decision::Refuse(Reason::ToolChanged);
    }
    match rules.mode(&asked.call.name) {
        MODE_ALLOW => {}
        MODE_ASK => {
            // an answer to another call, or to this call before it changed,
            // is no answer to this one
            let answer = standing
                .approval
                .filter(|approval| &approval.call == asked.named);
            match answer {
                None => return Decision::AwaitApproval,
                Some(approval) if !approval.approved => {
                    return Decision::Refuse(Reason::Denied);
                }
                Some(_) => {}
            }
        }
        // `block`: no
        _ => return Decision::Refuse(Reason::Blocked),
    }
    // last, so an approval the user has just signed counts as being seen
    // The time of the user's last commit is the user's own word, by their
    // own clock. A clock set ahead keeps rules fresh for longer, and that is
    // the user's to do: the limit is theirs.
    if let Some(fresh_for) = rules.fresh_for_seconds {
        let fresh = standing.last_commit_micros.is_some_and(|seen| {
            let age = standing.now_micros.saturating_sub(seen);
            fresh_for > 0 && age < fresh_for.saturating_mul(1_000_000)
        });
        if !fresh {
            return Decision::Refuse(Reason::Stale);
        }
    }
    Decision::Run
}
