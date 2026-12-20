//! The user's peer of Geese, as an app.
//!
//! Starting it starts the peer: its keys, its repos and its tunnel are
//! in this process, and the window is the only way in. It reads the
//! same config file `geese run` does, from `GEESE_CONFIG` or from
//! `me.toml` in the app's own config folder.

mod add;
mod model;
#[cfg(test)]
mod tests;
mod view;
mod work;

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rune::dirs::AppDirs;
use rune::{App, AppSpec};
use tokio::sync::mpsc;

use crate::model::{Phase, Seat};
use crate::view::State;
use crate::work::{Show, Shown};

/// The name of the app's own folders.
const APP: &str = "geese";

/// The config file: the one `named` in `GEESE_CONFIG`, or `me.toml` in
/// the app's own config `folder`. Never one that happens to be wherever
/// the app was started from.
fn config(named: Option<OsString>, folder: Option<PathBuf>) -> Result<PathBuf, String> {
    // set to nothing is not set: there is no file with no name
    let named = named.filter(|named| !named.is_empty());
    match (named, folder) {
        (Some(named), _) => Ok(named.into()),
        (None, Some(folder)) => Ok(folder.join("me.toml")),
        (None, None) => Err(
            "no folder for this app's config could be found: say which file describes your \
             peer in GEESE_CONFIG"
                .to_owned(),
        ),
    }
}

/// Write the app's own config file `config` the first time the app is
/// started, and leave one that is there alone. It describes a peer of
/// the user's own that names nobody yet, kept under `kept`: its keys,
/// and so its DID and its pen, are minted there when it starts. It
/// names no place but this machine's own folders and loopback.
fn first(config: &Path, kept: &Path) -> Result<(), String> {
    let said = |error: std::io::Error| format!("{} cannot be written: {error}", config.display());
    let quoted = |folder: &str| {
        let path = kept.join(folder);
        let text = path
            .to_str()
            .map(|text| toml::Value::from(text).to_string());
        text.ok_or_else(|| format!("{} is not a path that can be written down", path.display()))
    };
    let text = format!(
        "# Written by Geese the first time it was started. It is yours to change.\n\
         name = \"me\"\nrole = \"user\"\nstate = {}\n\n\
         # no endpoint: this peer sends first, from any free port\n\
         [tunnel]\ninterface = \"geese\"\nport = 0\nserve_port = 2583\n\n\
         [dashboard]\nlisten = \"127.0.0.1:0\"\narchive = {}\n",
        quoted("state")?,
        quoted("archive")?,
    );
    if config.exists() {
        return Ok(());
    }
    if let Some(folder) = config.parent() {
        std::fs::create_dir_all(folder).map_err(said)?;
    }
    // whole or not there, and never put over one that is: a draft of
    // this start's own is linked into place, which fails where a file is
    let draft = config.with_extension(format!("toml.{}", std::process::id()));
    std::fs::write(&draft, text).map_err(said)?;
    let linked = std::fs::hard_link(&draft, config);
    drop(std::fs::remove_file(&draft));
    match linked {
        Err(there) if there.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        linked => linked.map_err(said),
    }
}

/// A name, and what makes a new window the picture of that name.
type Scene = (&'static str, fn(&mut State));

/// A window that is connecting, for a picture of it.
fn connecting(state: &mut State) {
    let seat = |name: &str, role, connected| Seat {
        name: name.to_owned(),
        role,
        connected,
    };
    state.phase = Phase::Connecting {
        door: "127.0.0.1:8100".to_owned(),
        seats: vec![
            seat("thinker", "model", true),
            seat("clock", "service", false),
        ],
    };
}

fn main() {
    // pictures of the window with no peer behind it: `--snap out.png
    // --scene running`
    let scenes: &[Scene] = &[
        ("connecting", connecting),
        ("running", |state| state.phase = model::sample()),
        ("empty", |state| {
            state.phase = Phase::Running(model::Look::default());
        }),
        ("services", |state| {
            state.phase = model::sample();
            state.services = true;
        }),
        ("adding", |state| {
            state.phase = model::sample();
            state.services = true;
            state.show(Shown::Found(model::sample_offer()));
        }),
        ("walked", |state| {
            state.phase = model::sample();
            let (call, walk) = model::sample_walk();
            state.show(Shown::Walked(call, walk));
        }),
    ];
    let app = App::new(AppSpec {
        scenes,
        ..AppSpec::without_init("Geese", (520.0, 720.0), view::view)
    });
    let handle = app.handle();
    let show: Show = Arc::new(move |shown: Shown| {
        handle.update(move |state: &mut State, _| state.show(shown));
    });
    let (tell, told) = mpsc::unbounded_channel();
    // a picture of a scene is of the scene: no peer is started under it
    if !std::env::args().any(|argument| argument == "--scene") {
        let dirs = AppDirs::new(APP);
        let folder = dirs.as_ref().map(|dirs| dirs.config().to_owned());
        let named = std::env::var_os("GEESE_CONFIG").filter(|named| !named.is_empty());
        // a file the user named is theirs to write; the app's own is
        // written the first time there is none
        let own = dirs.filter(|_| named.is_none());
        let config = config(named, folder).and_then(|config| {
            own.map_or(Ok(()), |dirs| first(&config, dirs.data()))?;
            Ok(config)
        });
        work::start(config, show, told);
    }
    app.init(move || State::new(tell)).run();
}
