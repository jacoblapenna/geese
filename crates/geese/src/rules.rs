//! What a service may be asked to do, as the user signed it, and the
//! records that say what became of a call.
//!
//! The user's peer keeps one repo nobody else reads, its main repo, and
//! the user's decisions about every service are records there:
//!
//! | Record | What it is | Whose repo |
//! | --- | --- | --- |
//! | [`Rules`] | what each tool of one service needs before a call to it is written | the user's main repo |
//! | [`Approval`] | the user's yes or no to one exact call that waits there | the user's main repo |
//! | [`Refusal`] | a call that has no result, and why | the main repo, or the service peer's own |
//!
//! The rules are read by one piece of code, [`crate::gate`], before it
//! writes anything in the repo a service reads. They start from no:
//!
//! - With no rules for a service, nothing is written to it. Deleting
//!   the rules stops every call not yet written; one already written
//!   has been asked for, and the service may still run it.
//! - A tool's call is written unasked only if the rules say `allow`,
//!   for it by name or for every tool the rules do not name.
//! - An approval names one call by address and hash. It cannot be used
//!   for another call, or for that call changed.
//!
//! What an MCP server says about its own tools, a "read-only" hint
//! included, plays no part here. It is the server's claim.

use std::collections::HashSet;

use fastatp::lexicon::{Lexicon, LexiconObject};

use crate::records::{Call, Record, Ref};

/// A call of the tool is written with no approval.
pub const MODE_ALLOW: &str = "allow";
/// Each call of the tool waits for the user's yes.
pub const MODE_ASK: &str = "ask";
/// No call of the tool is written.
pub const MODE_BLOCK: &str = "block";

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

/// The user, in their main repo: what one service may be asked to do.
///
/// It is kept under the service's DID ([`Rules::key`]), so there is one
/// for a service. This record is the whole of the permission. Nobody is
/// handed a key: with no such record nothing is written to the repo the
/// service reads, and deleting it stops every call not yet written.
#[derive(Lexicon, Debug, Clone, PartialEq, Eq)]
#[lexicon(nsid = "here.geese.rules", key = "any")]
pub struct Rules {
    /// The service these rules are for: the DID of the repo it writes.
    #[lexicon(format = "did")]
    pub service: String,
    /// What each named tool needs.
    pub tools: Vec<ToolRule>,
    /// What a tool not named above needs: `allow`, `ask` or `block`.
    /// `allow` with no tool named is every tool allowed, and is the
    /// user's to say in so many words.
    #[lexicon(known_values("allow", "ask", "block"))]
    pub otherwise: String,
    /// When the user wrote this.
    #[lexicon(rename = "createdAt", format = "datetime")]
    pub created_at: String,
}

impl Rules {
    /// The record key the rules for a service are kept under: its DID.
    #[must_use]
    pub fn key(service: &str) -> &str {
        service
    }

    /// What the tool of this name needs: `allow`, `ask` or `block`.
    ///
    /// It answers `block` for a mode it does not know, whatever the
    /// record says: rules that skipped [`Record::check`] still cannot
    /// open a door.
    #[must_use]
    pub fn mode(&self, tool: &str) -> &'static str {
        let named = self.tools.iter().find(|rule| rule.name == tool);
        let mode = named.map_or(self.otherwise.as_str(), |rule| rule.mode.as_str());
        match mode {
            MODE_ALLOW => MODE_ALLOW,
            MODE_ASK => MODE_ASK,
            _ => MODE_BLOCK,
        }
    }
}

impl Record for Rules {
    fn check(&self) -> Result<(), String> {
        if ![MODE_ALLOW, MODE_ASK, MODE_BLOCK].contains(&self.otherwise.as_str()) {
            return Err(format!(
                "`otherwise` is {:?}, not allow, ask or block",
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
        Ok(())
    }
}

/// The user, in their main repo: yes or no to one call that waits there.
///
/// It is kept under a key made from the call's address and hash
/// ([`Approval::key`]), so there is one answer to a call and the gate
/// finds it without searching.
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

/// Why a call has no result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    /// The user has signed no rules for the service. Said by the gate.
    NoRules,
    /// The rules block the tool. Said by the gate.
    Blocked,
    /// The user said no to this call. Said by the gate.
    Denied,
    /// The call is for a tool record the service peer does not hold now.
    ToolChanged,
    /// The call was written and the service gave no answer that can be
    /// kept: it refused, it stopped, or what it said is not a result.
    Failed,
    /// The service peer stopped while the call was with the service.
    Interrupted,
}

impl Reason {
    /// Every reason there is.
    pub const ALL: [Reason; 6] = [
        Reason::NoRules,
        Reason::Blocked,
        Reason::Denied,
        Reason::ToolChanged,
        Reason::Failed,
        Reason::Interrupted,
    ];

    /// The reason as a refusal record says it.
    #[must_use]
    pub fn code(self) -> &'static str {
        match self {
            Reason::NoRules => "no-rules",
            Reason::Blocked => "blocked",
            Reason::Denied => "denied",
            Reason::ToolChanged => "tool-changed",
            Reason::Failed => "failed",
            Reason::Interrupted => "interrupted",
        }
    }

    /// The reason, for a person.
    #[must_use]
    pub fn says(self) -> &'static str {
        match self {
            Reason::NoRules => {
                "the user has signed no rules for this service, so nothing is asked of it"
            }
            Reason::Blocked => "the user's rules block this tool",
            Reason::Denied => "the user said no to this call",
            Reason::ToolChanged => {
                "the call is for a tool this service does not offer, or has changed since"
            }
            Reason::Failed => {
                "the call was sent, and the service gave no answer that can be kept. It may \
                 have run"
            }
            Reason::Interrupted => {
                "this service peer stopped while the call was with the service, so it is not \
                 known whether it ran. It is not run again"
            }
        }
    }
}

/// In the user's main repo or a service peer's own: a call that has no
/// result, and why.
///
/// Every call ends in a record. One the service answered ends in a
/// result, and any other ends here, so the loop that works for the user
/// is never left waiting on a call nobody will answer. A refusal in the
/// main repo is of a call that was never written to the service: the
/// rules did not let it through, or the user said no. A service peer's
/// own are `tool-changed`, of a call it did not run, and `failed` and
/// `interrupted`, of a call that may have run, written so that it is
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
        "blocked",
        "denied",
        "tool-changed",
        "failed",
        "interrupted"
    ))]
    pub reason: String,
    /// Why, for a person.
    #[lexicon(max_graphemes = 1000)]
    pub detail: String,
    /// When it was refused.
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
