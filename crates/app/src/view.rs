//! The window: what the peer has to show, and the few things the user
//! does with it.

use rune::tok::{self, Theme, radius, type_};
use rune::{Color, Cx, El, ScrollSpec, TextEdit, col, el, row, text, text_input};
use tokio::sync::mpsc::UnboundedSender;

use crate::model::{Ask, Call, Look, Named, Offer, Phase, Seat, Service, Walk};
use crate::work::{Shown, Tell};

/// The window's state: what it was last told, and what is being typed.
pub struct State {
    /// How far the peer has got.
    pub phase: Phase,
    /// What the user is typing to ask for.
    pub words: TextEdit,
    /// The last thing that could not be done, until something can.
    pub refused: Option<String>,
    /// The calls the user has answered and the peer has not yet shown
    /// as answered: one answer is enough.
    answered: Vec<Named>,
    /// Whether the services are shown, in place of what was asked.
    pub services: bool,
    /// The call last walked back, and the way from the words to it.
    walked: Option<(Named, Walk)>,
    /// The name of a server in the registry, being typed.
    pub find: TextEdit,
    /// The server found, and what adding it would do.
    offer: Option<Offer>,
    /// The user's own name for the service being added, being typed.
    pub called: TextEdit,
    /// Whether a service is being started.
    adding: bool,
    /// A model to add, being typed.
    pub thinking: Thinking,
    tell: UnboundedSender<Tell>,
}

/// What is typed of a model to add.
#[derive(Default)]
pub struct Thinking {
    /// The user's own name for it.
    pub called: TextEdit,
    /// Where its API is.
    pub endpoint: TextEdit,
    /// The model's name there.
    pub name: TextEdit,
    /// How many seconds one answer is waited for.
    pub patience: TextEdit,
    /// Whether its peer is being started.
    starting: bool,
}

impl State {
    /// A window that tells the peer what the user does through `tell`.
    pub fn new(tell: UnboundedSender<Tell>) -> State {
        State {
            phase: Phase::Starting,
            words: TextEdit::new(""),
            refused: None,
            answered: Vec::new(),
            services: false,
            walked: None,
            find: TextEdit::new(""),
            offer: None,
            called: TextEdit::new(""),
            adding: false,
            thinking: Thinking::default(),
            tell,
        }
    }

    /// Take in what the peer says.
    pub fn show(&mut self, shown: Shown) {
        match shown {
            Shown::Phase(phase) => {
                if let Phase::Running(look) = &phase {
                    // an answer the peer has shown is no longer on its way
                    self.answered.retain(|named| look.waits(named));
                }
                // the peer starts again when a service was added: the
                // form is done with
                if self.adding && !matches!(phase, Phase::Running(_)) {
                    self.adding = false;
                    self.offer = None;
                    self.find = TextEdit::new("");
                    self.called = TextEdit::new("");
                }
                if self.thinking.starting && !matches!(phase, Phase::Running(_)) {
                    self.thinking = Thinking::default();
                }
                self.phase = phase;
            }
            Shown::Refused(tell, why) => {
                match tell {
                    // what was typed is not lost with the refusal
                    Tell::Ask(words) if self.words.text.is_empty() => {
                        self.words = TextEdit::new(&words);
                    }
                    Tell::Ask(_) => {}
                    Tell::Decide { call, .. } => self.answered.retain(|named| named != &call),
                    Tell::Add(_) => self.adding = false,
                    Tell::Think { .. } => self.thinking.starting = false,
                    Tell::Rule { .. } | Tell::Walk(_) | Tell::Find(_) => {}
                }
                self.refused = Some(why);
            }
            Shown::Walked(call, walk) => self.walked = Some((call, walk)),
            Shown::Found(offer) => {
                self.called = TextEdit::new(&offer.called);
                self.offer = Some(offer);
            }
        }
    }

    /// Tell the peer, and say whether it could be told.
    fn tell(&mut self, tell: Tell) -> bool {
        let told = self.tell.send(tell).is_ok();
        self.refused = (!told).then(|| "the peer has stopped".to_owned());
        told
    }

    fn ask(&mut self) {
        let words = self.words.text.trim().to_owned();
        // what was typed stays until the peer has it
        if !words.is_empty() && self.tell(Tell::Ask(words)) {
            self.words = TextEdit::new("");
        }
    }

    fn decide(&mut self, service: String, call: Named, approved: bool) {
        let decided = Tell::Decide {
            service,
            call: call.clone(),
            approved,
        };
        if self.tell(decided) {
            self.answered.push(call);
        }
    }
}

impl State {
    /// Ask the registry for the server whose name was typed.
    fn find(&mut self) {
        let name = self.find.text.trim().to_owned();
        if !name.is_empty() && !self.adding {
            // what was found before is not what is being looked for now
            self.offer = None;
            self.tell(Tell::Find(name));
        }
    }

    /// Add the server found, under the name typed for it. Once is
    /// enough: a container is being started.
    fn add(&mut self) {
        let called = self.called.text.trim().to_owned();
        if !self.adding && !called.is_empty() && self.tell(Tell::Add(called)) {
            self.adding = true;
        }
    }

    /// Add the model typed. Once is enough: a container is being
    /// started. What is left out is said by the peer, not guessed here.
    fn think(&mut self) {
        let typed = |edit: &TextEdit| edit.text.trim().to_owned();
        let think = Tell::Think {
            called: typed(&self.thinking.called),
            endpoint: typed(&self.thinking.endpoint),
            model: typed(&self.thinking.name),
            patience: typed(&self.thinking.patience),
        };
        let named = !self.thinking.called.text.trim().is_empty();
        if named && !self.thinking.starting && self.tell(think) {
            self.thinking.starting = true;
        }
    }

    /// Ask where `call` came from, or put away the answer if it is the
    /// one shown.
    fn walk(&mut self, call: Named) {
        if self
            .walked
            .as_ref()
            .is_some_and(|(walked, _)| walked == &call)
        {
            self.walked = None;
        } else {
            self.tell(Tell::Walk(call));
        }
    }
}

/// The whole window.
pub fn view(state: &State, cx: &mut Cx<State>) -> El {
    let t = tok::theme(cx.system_dark());
    let dark = cx.system_dark();
    let body = match &state.phase {
        Phase::Starting => note("Starting your peer.", t.text_secondary),
        Phase::Stopped(why) => col()
            .key("stopped")
            .w_full()
            .gap(8.0)
            .child(note("Your peer is not running.", t.text))
            .child(note(why, t.text_secondary)),
        Phase::Connecting { door, seats } => connecting(state, door, seats, &t, dark),
        Phase::Running(look) => running(state, look, &t, dark),
    };
    let mut page = col()
        .w_full()
        .h_full()
        .padding(20.0)
        .gap(16.0)
        .fill(t.bg)
        .child(text("Geese").font(type_::TITLE).color(t.text));
    if let Some(why) = &state.refused {
        page = page.child(note(why, t.text).key("refused"));
    }
    page.child(body)
}

fn note(words: &str, color: Color) -> El {
    let words = text(words.to_owned()).font(type_::BODY).color(color);
    words.w_full().wrap()
}

/// A line of smaller words, wrapped at the width it is given.
fn small(words: impl Into<String>, t: &Theme) -> El {
    let words = text(words.into()).font(type_::LABEL);
    words.color(t.text_secondary).wrap()
}

fn button(key: String, label: &str, fill: Color, t: &Theme) -> El {
    el().key(key)
        .role("button")
        .label(label.to_owned())
        .focusable(true)
        .h(32.0)
        .px(14.0)
        .center()
        .radius(radius::SM)
        .fill(fill)
        .child(text(label.to_owned()).font(type_::LABEL).color(t.text))
}

fn card(key: String, t: &Theme) -> El {
    col()
        .key(key)
        .w_full()
        .padding(14.0)
        .gap(8.0)
        .radius(radius::SM)
        .fill(t.card)
}

/// The model and each service, and a way to connect the ones that are
/// not: a link to this peer's own door, which sends the browser on to
/// that peer's own page.
fn connecting(state: &State, door: &str, seats: &[Seat], t: &Theme, dark: bool) -> El {
    let mut list = col().key("seats").w_full().gap(8.0);
    for seat in seats {
        let name = &seat.name;
        let state = if seat.connected {
            small("Connected", t)
        } else {
            button(
                format!("connect-{name}"),
                "Connect",
                tok::accent(0, dark),
                t,
            )
            .href(format!("http://{door}/connect/{name}"))
        };
        let named = col()
            .grow(1.0)
            .gap(2.0)
            .child(text(name.clone()).font(type_::BODY).color(t.text))
            .child(small(seat.role, t));
        list = list.child(
            card(format!("seat-{name}"), t)
                .child(row().w_full().center_y().child(named).child(state)),
        );
    }
    let why = "Connect the model and each service. Each opens in your browser, on that \
               peer's own page, which shows who is asking before it agrees.";
    col()
        .w_full()
        .gap(12.0)
        .child(note(why, t.text_secondary))
        .child(list)
        .child(adding(state, t, dark))
}

/// One line to type in, as wide as it is given.
fn typed(key: &str, label: &str, edit: &TextEdit, t: &Theme) -> El {
    text_input(edit, type_::BODY)
        .key(key.to_owned())
        .label(label.to_owned())
        .placeholder(label.to_owned(), t.text_secondary)
        .color(t.text)
        .grow(1.0)
        .h(40.0)
        .padding(10.0)
        .radius(radius::SM)
        .fill(t.bg)
}

/// Adding a service: look a server up in the registry, see what would
/// be run, and start it.
fn adding(state: &State, t: &Theme, dark: bool) -> El {
    let why = "A service is an MCP server today, and not yet a peer, so somebody has to run \
               its program. Your Geese looks it up in your registry and runs it in a \
               container of its own, with nothing of yours in it.";
    let find = typed(
        "find-name",
        "A server's name in the registry",
        &state.find,
        t,
    )
    .on_edit(|s: &mut State| &mut s.find)
    .on_submit(|s: &mut State, _| s.find());
    let look = button("find".to_owned(), "Look up", t.control_off, t)
        .h(40.0)
        .on_press(State::find);
    let mut shown = card("add".to_owned(), t)
        .child(text("Add a service").font(type_::BODY).color(t.text))
        .child(small(why, t).w_full())
        .child(row().w_full().gap(8.0).child(find).child(look));
    let Some(offer) = &state.offer else {
        return shown;
    };
    let mono = |words: &str| {
        let words = text(words.to_owned()).font(type_::MONO_CAPTION);
        words.color(t.text_secondary).w_full().wrap()
    };
    shown = shown
        .child(note(&offer.name, t.text).key("offer"))
        .child(small(offer.description.clone(), t).w_full())
        .child(small("It would run, in a container from the image below:", t).w_full())
        .child(mono(&offer.command))
        .child(mono(&offer.image));
    if !offer.typed.is_empty() {
        let typed = format!(
            "You will type these on its own page, and nowhere else: {}",
            offer.typed.join(", ")
        );
        shown = shown.child(small(typed, t).w_full());
    }
    if state.adding {
        return shown.child(small("Starting it.", t).key("adding"));
    }
    let called = typed("add-name", "Your name for it", &state.called, t)
        .on_edit(|s: &mut State| &mut s.called)
        .on_submit(|s: &mut State, _| s.add());
    let start = button("add-start".to_owned(), "Start it", tok::accent(0, dark), t)
        .h(40.0)
        .on_press(State::add);
    shown.child(row().w_full().gap(8.0).child(called).child(start))
}

/// Adding a model: say where it is and what it is called, and start a
/// peer for it.
fn thinking(state: &State, t: &Theme, dark: bool) -> El {
    let why = "A model is behind an API today, and not yet a peer, so your Geese runs a peer \
               for it in a container of its own. Its API is called from inside that \
               container, where this machine is host.docker.internal and not 127.0.0.1.";
    let mut shown = card("add-model".to_owned(), t)
        .child(text("Add a model").font(type_::BODY).color(t.text))
        .child(
            note(
                "No model is added yet. Nothing can be asked until one is.",
                t.text,
            )
            .key("no-model"),
        )
        .child(small(why, t).w_full());
    if state.thinking.starting {
        return shown.child(small("Starting it.", t).key("model-adding"));
    }
    let line = |el: El| {
        row()
            .w_full()
            .child(el.on_submit(|s: &mut State, _| s.think()))
    };
    let of = &state.thinking;
    shown = shown
        .child(line(
            typed("model-called", "Your name for it", &of.called, t)
                .on_edit(|s: &mut State| &mut s.thinking.called),
        ))
        .child(line(
            typed(
                "model-endpoint",
                "Where its chat completions API is",
                &of.endpoint,
                t,
            )
            .on_edit(|s: &mut State| &mut s.thinking.endpoint),
        ))
        .child(line(
            typed("model-name", "The model's name there", &of.name, t)
                .on_edit(|s: &mut State| &mut s.thinking.name),
        ))
        .child(line(
            typed(
                "model-patience",
                "Seconds to wait for one answer",
                &of.patience,
                t,
            )
            .on_edit(|s: &mut State| &mut s.thinking.patience),
        ));
    let start = button("model-add".to_owned(), "Start it", tok::accent(0, dark), t)
        .h(40.0)
        .on_press(State::think);
    shown.child(row().child(start))
}

fn running(state: &State, look: &Look, t: &Theme, dark: bool) -> El {
    let field = text_input(&state.words, type_::BODY)
        .key("words")
        .label("What do you want done?")
        .placeholder("What do you want done?", t.text_secondary)
        .color(t.text)
        .grow(1.0)
        .h(40.0)
        .padding(10.0)
        .radius(radius::SM)
        .fill(t.card)
        .on_edit(|s: &mut State| &mut s.words)
        .on_submit(|s: &mut State, _| s.ask());
    let ask = button("ask".to_owned(), "Ask", tok::accent(0, dark), t)
        .h(40.0)
        .on_press(State::ask);
    let mut page = col()
        .w_full()
        .grow(1.0)
        .shrink()
        .gap(12.0)
        .child(row().w_full().gap(8.0).child(field).child(ask));
    let tab = |key: &str, label: &str, services: bool| {
        let fill = if state.services == services {
            tok::accent(0, dark)
        } else {
            t.control_off
        };
        button(key.to_owned(), label, fill, t).on_press(move |s: &mut State| s.services = services)
    };
    let tabs = row()
        .gap(8.0)
        .child(tab("tab-asks", "Asked", false))
        .child(tab("tab-services", "Services", true));
    page = page.child(tabs);
    for service in &look.services {
        if let Some(trouble) = &service.trouble {
            let words = format!("{} is not being read: {trouble}", service.name);
            page = page.child(note(&words, t.text_secondary));
        }
    }
    let mut list = col()
        .key("list")
        .w_full()
        .grow(1.0)
        .shrink()
        .gap(10.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });
    if state.services {
        if look.services.is_empty() {
            list = list.child(note("No service is connected.", t.text_secondary));
        }
        for service in &look.services {
            list = list.child(ruled(service, t, dark));
        }
        list = list.child(adding(state, t, dark));
    } else {
        if look.model.is_none() {
            list = list.child(thinking(state, t, dark));
        } else if look.asks.is_empty() {
            list = list.child(note("Nothing asked yet.", t.text_secondary));
        }
        for ask in &look.asks {
            list = list.child(asked(ask, state, t, dark));
        }
    }
    page.child(list)
}

/// A service and what it may do: each tool it offers, with the three
/// things the user's rules can say of a call to it.
fn ruled(service: &Service, t: &Theme, dark: bool) -> El {
    let name = &service.name;
    let mut shown = card(format!("service-{name}"), t)
        .child(text(name.clone()).font(type_::BODY).color(t.text));
    if service.tools.is_empty() {
        shown = shown.child(small("It offers no tools yet.", t));
    }
    let status = service.status.as_ref();
    if let Some(needs) = status.and_then(|status| status.needs.as_ref()) {
        // the service's own words: it may wait on its server, not the user
        let waits = format!("Not ready: {needs}");
        shown = shown.child(note(&waits, t.text).key(format!("needs-{name}")));
    }
    // what a service's server needs is typed on that service's own page,
    // in the container that keeps it, and never in this window
    if let Some(login) = status.and_then(|status| status.login.as_ref()) {
        let open = button(
            format!("login-{name}"),
            "Open its own page",
            t.control_off,
            t,
        );
        shown = shown.child(row().child(open.href(login.clone())));
    }
    // a tool is keyed by its place: its name is the service's to choose
    for (place, tool) in service.tools.iter().enumerate() {
        let mode = |mode: &'static str, label: &str| {
            let fill = if tool.mode == mode {
                tok::accent(0, dark)
            } else {
                t.control_off
            };
            let rule = Tell::Rule {
                service: name.clone(),
                tool: tool.name.clone(),
                mode: mode.to_owned(),
            };
            button(format!("mode-{name}-{place}-{mode}"), label, fill, t).on_press(
                move |s: &mut State| {
                    s.tell(rule.clone());
                },
            )
        };
        let mut said = col()
            .grow(1.0)
            .gap(2.0)
            .child(text(tool.name.clone()).font(type_::BODY).color(t.text));
        if let Some(does) = &tool.description {
            said = said.child(small(does.clone(), t).w_full());
        }
        let modes = row()
            .gap(6.0)
            .child(mode("allow", "Allow"))
            .child(mode("ask", "Ask me"))
            .child(mode("block", "Block"));
        shown = shown.child(col().w_full().gap(6.0).child(said).child(modes));
    }
    shown
}

fn asked(ask: &Ask, state: &State, t: &Theme, dark: bool) -> El {
    let key = &ask.key;
    let mut shown = card(format!("ask-{key}"), t)
        .child(note(&ask.words, t.text))
        .child(small(format!("{}: {}", ask.state, ask.detail), t).w_full());
    for call in &ask.calls {
        shown = shown.child(called(key, call, state, t, dark));
    }
    if let Some(answer) = &ask.answer {
        shown = shown.child(note(answer, t.text).key(format!("answer-{key}")));
    }
    shown
}

/// One tool call: what would be run, how it stands, and when it waits
/// on the user, the two answers.
fn called(ask: &str, call: &Call, state: &State, t: &Theme, dark: bool) -> El {
    // a call is its address and its hash: two calls that say the same
    // thing have one hash and two record keys
    let rkey = call.call.uri.rsplit('/').next().unwrap_or_default();
    let key = format!("{ask}-{rkey}-{}", call.call.cid);
    let what = format!("{} · {}", call.service, call.tool);
    let mut shown = col()
        .key(format!("call-{key}"))
        .w_full()
        .gap(6.0)
        .child(
            row()
                .w_full()
                .gap(8.0)
                .center_y()
                .child(text(what).font(type_::BODY).color(t.text).grow(1.0))
                .child(small(call.state.clone(), t)),
        )
        .child(
            text(call.arguments.to_string())
                .font(type_::MONO_CAPTION)
                .color(t.text_secondary)
                .w_full()
                .wrap(),
        );
    if state.answered.contains(&call.call) {
        shown =
            shown.child(small("Your answer is being signed.", t).key(format!("answered-{key}")));
    } else if call.needs_you {
        let answer = |approved: bool| {
            let (service, named) = (call.service.clone(), call.call.clone());
            move |s: &mut State| s.decide(service.clone(), named.clone(), approved)
        };
        let approve = button(format!("approve-{key}"), "Approve", tok::accent(0, dark), t);
        let deny = button(format!("deny-{key}"), "Deny", t.control_off, t);
        shown = shown.child(
            row()
                .gap(8.0)
                .child(approve.on_press(answer(true)))
                .child(deny.on_press(answer(false))),
        );
    }
    if let Some(result) = &call.result {
        shown = shown.child(small(result.clone(), t).w_full());
    }
    if let Some(refusal) = &call.refusal {
        shown = shown.child(small(format!("{}: {}", refusal.reason, refusal.detail), t).w_full());
    }
    let walked = state
        .walked
        .as_ref()
        .filter(|(walked, _)| walked == &call.call);
    let label = if walked.is_some() {
        "Hide where this came from"
    } else {
        "Where did this come from?"
    };
    let named = call.call.clone();
    let walk = button(format!("walk-{key}"), label, t.control_off, t)
        .on_press(move |s: &mut State| s.walk(named.clone()));
    shown = shown.child(row().child(walk));
    if let Some((_, walk)) = walked {
        // each record on the way, and the peer whose signature is on it
        let mut way = col().key(format!("walked-{key}")).w_full().gap(6.0);
        for step in &walk.steps {
            let by = text(format!("signed by {}", step.by)).font(type_::MONO_CAPTION);
            way = way
                .child(small(format!("{}: {}", step.what, step.says), t).w_full())
                .child(by.color(t.text_secondary).w_full().wrap());
        }
        shown = shown.child(way);
    }
    shown
}
