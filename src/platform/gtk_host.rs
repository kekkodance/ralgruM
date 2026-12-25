//! The single GTK thread shared by every Linux desktop integration.
//!
//! Two features of the Linux port need GTK in the process: the tray icon
//! (tray-icon's gtk feature rides on libappindicator, and muda's menu
//! items only fire their activation callbacks while a GTK loop runs)
//! and the sign-in webview (wry's WebKitGTK backend requires `gtk::init`
//! on the thread that creates the webview). The `gtk` crate enforces a
//! single GTK thread per process: it records whichever thread first called
//! `gtk::init` as the main thread and panics when a second thread tries to
//! initialize. A private thread per feature would therefore crash the app,
//! so this module owns exactly one "ralgrum-gtk" thread and every GTK call
//! in the process is dispatched onto it.
//!
//! The thread runs `gtk::main()` so GLib blocks in `poll` with zero idle CPU
//! usage while still dispatching menu activations, webview rendering, and
//! submitted jobs immediately via `glib::MainContext::default().invoke(...)`.
//!
//! Closures are `Send` and run entirely on the GTK thread, so widgets
//! created inside a closure stay there for their whole lifetime, which is
//! what GTK's thread affinity requires. Return values travel back through
//! channels the caller owns and the closure closes itself.

use std::sync::{Mutex, OnceLock, mpsc};

/// Handle to the shared GTK thread. Cloning is cheap and every clone
/// submits to the same thread; the thread itself is never joined and ends
/// with the process.
#[derive(Clone, Copy)]
pub(crate) struct GtkHostHandle;

impl GtkHostHandle {
    /// Runs the closure on the GTK thread. Never blocks the caller; results
    /// come back through a channel the closure closes itself.
    pub(crate) fn submit(&self, job: impl FnOnce() + Send + 'static) {
        gtk::glib::MainContext::default().invoke(move || {
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(job)).is_err() {
                crate::diagnostics::event(
                    "ERROR",
                    "GTK host job panicked; keeping the GTK host available",
                );
            }
        });
    }
}

/// The process-wide GTK thread. The `OnceLock` (rather than a `LazyLock`)
/// is deliberate: starting the host runs a thread spawn plus `gtk::init`,
/// and both failures must reach the caller as an error instead of
/// panicking inside a lazy initializer.
static HOST: OnceLock<GtkHostHandle> = OnceLock::new();
static INIT_LOCK: Mutex<()> = Mutex::new(());

/// Starts the shared GTK thread, or returns a handle to it when it is
/// already running. The returned error only describes a thread spawn or
/// `gtk::init` failure, both of which leave the host unavailable for the
/// rest of the process.
pub(crate) fn spawn() -> Result<GtkHostHandle, String> {
    if let Some(handle) = HOST.get() {
        return Ok(*handle);
    }

    let _guard = INIT_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(handle) = HOST.get() {
        return Ok(*handle);
    }

    // gtk::init must run on the thread that will own the widgets, and
    // callers must not invoke jobs on the default MainContext until
    // gtk::main() has acquired it. Sending readiness from an idle callback
    // scheduled right before gtk::main() guarantees both.
    let (init_sender, init_receiver) = mpsc::channel::<Result<(), String>>();
    let spawned = std::thread::Builder::new()
        .name("ralgrum-gtk".to_string())
        .spawn(move || run(init_sender));
    let init_result = match spawned {
        Ok(_) => init_receiver
            .recv()
            .map_err(|_| "gtk host thread died before gtk::init".to_string())?,
        Err(error) => Err(format!("could not spawn the gtk host thread: {error}")),
    };

    init_result?;
    let handle = GtkHostHandle;
    let _ = HOST.set(handle);
    Ok(handle)
}

/// Runs `gtk::init` and then enters `gtk::main()` on the GTK thread.
fn run(init_sender: mpsc::Sender<Result<(), String>>) {
    if let Err(error) = gtk::init() {
        let _ = init_sender.send(Err(format!("gtk::init failed: {error}")));
        return;
    }

    gtk::glib::idle_add_local_once(move || {
        let _ = init_sender.send(Ok(()));
    });
    gtk::main();
}
