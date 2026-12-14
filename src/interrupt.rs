//! Ctrl+C handling for the interactive session.
//!
//! Without a handler, Ctrl+C during a long command (like `ml logs -f`) kills
//! the whole `solo` process. The interactive session installs a handler that
//! only records the press; long running commands check for it and stop, and the
//! session returns to the prompt. Single commands run from the shell keep the
//! default behaviour, where Ctrl+C simply ends the process.

use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Result, bail};
use tokio::sync::Notify;

static INSTALLED: AtomicBool = AtomicBool::new(false);
#[cfg(not(test))]
static PRESSED: AtomicBool = AtomicBool::new(false);
// Tests run in parallel threads; a per-thread flag keeps a test that presses
// Ctrl+C from interrupting other tests (like snapshot packing).
#[cfg(test)]
thread_local! {
    static PRESSED: AtomicBool = const { AtomicBool::new(false) };
}

fn set_pressed(value: bool) {
    #[cfg(not(test))]
    PRESSED.store(value, Ordering::SeqCst);
    #[cfg(test)]
    PRESSED.with(|flag| flag.store(value, Ordering::SeqCst));
}
/// Wakes every [`wait`] at the same moment, so nested waits agree on who saw
/// the press first.
static WAKE: Notify = Notify::const_new();

/// Catches Ctrl+C from now on instead of letting it end the process.
pub fn install() -> Result<()> {
    if !INSTALLED.swap(true, Ordering::SeqCst) {
        ctrlc::set_handler(|| {
            set_pressed(true);
            WAKE.notify_waiters();
        })?;
    }
    Ok(())
}

/// Forgets an earlier press, so it can't cancel the next command.
pub fn reset() {
    set_pressed(false);
}

/// Whether Ctrl+C was pressed since the last [`reset`].
pub fn pressed() -> bool {
    #[cfg(not(test))]
    return PRESSED.load(Ordering::SeqCst);
    #[cfg(test)]
    PRESSED.with(|flag| flag.load(Ordering::SeqCst))
}

/// Resolves once Ctrl+C is pressed. Never resolves when no handler is
/// installed, because then Ctrl+C ends the process anyway.
pub async fn wait() {
    loop {
        // Register before checking the flag, so a press in between still wakes us.
        let woken = WAKE.notified();
        if pressed() {
            return;
        }
        woken.await;
    }
}

/// Runs `future` until it finishes or Ctrl+C is pressed. Dropping the future
/// on Ctrl+C closes its SSH channels, which stops the remote command.
///
/// After Ctrl+C the future gets a short grace period, so a command that
/// handles Ctrl+C itself (like following a log) can finish cleanly even if the
/// handler fired between its own check and ours.
pub async fn cancellable<T>(future: impl Future<Output = Result<T>>) -> Result<T> {
    let mut future = std::pin::pin!(future);
    tokio::select! {
        biased;
        result = &mut future => return result,
        () = wait() => {}
    }
    match tokio::time::timeout(GRACE, future).await {
        Ok(result) => result,
        Err(_) => bail!("interrupted"),
    }
}

const GRACE: Duration = Duration::from_millis(200);

#[cfg(test)]
mod tests {
    use super::*;

    /// A command that notices Ctrl+C itself keeps its own result, even when the
    /// press lands after it was polled.
    #[tokio::test]
    async fn ctrl_c_cancels_commands() {
        let command = async {
            // Polled once (Pending) before the press arrives.
            tokio::task::yield_now().await;
            set_pressed(true);
            WAKE.notify_waiters();
            wait().await;
            Ok("stopped cleanly")
        };
        let result = cancellable(command).await;
        reset();
        assert_eq!(result.unwrap(), "stopped cleanly");

        // Other commands stop after the grace period.
        let command = async {
            set_pressed(true);
            WAKE.notify_waiters();
            std::future::pending::<()>().await;
            Ok(())
        };
        let result = cancellable(command).await;
        reset();
        assert!(result.unwrap_err().to_string().contains("interrupted"));
    }
}
