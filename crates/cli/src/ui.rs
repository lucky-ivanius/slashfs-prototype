use std::io::{BufRead, IsTerminal, Write};
use std::sync::atomic::{AtomicBool, Ordering};

static QUIET: AtomicBool = AtomicBool::new(false);
static YES: AtomicBool = AtomicBool::new(false);

/// Sets the global flags `-q` and `-y` for the rest of the process
pub fn set_flags(quiet: bool, yes: bool) {
    QUIET.store(quiet, Ordering::Relaxed);
    YES.store(yes, Ordering::Relaxed);
}

pub fn quiet() -> bool {
    QUIET.load(Ordering::Relaxed)
}

/// Prints a note to stderr, unless `-q` is given. Errors are printed whatever `-q` says
macro_rules! say {
    ($($arg:tt)*) => {
        if !$crate::ui::quiet() {
            eprintln!($($arg)*);
        }
    };
}
pub(crate) use say;

/// Asks before an action, unless `-y` already answered yes
#[expect(
    dead_code,
    reason = "`drives seed` (#111) and `members remove` (#113) confirm through it"
)]
pub fn confirm(question: &str) -> std::io::Result<bool> {
    if YES.load(Ordering::Relaxed) {
        return Ok(true);
    }
    ask(question)
}

/// Asks a yes-or-no question on stderr and reads the answer from stdin, whatever `-y` says.
/// Anything but `y` or `yes` is no
pub fn ask(question: &str) -> std::io::Result<bool> {
    let mut err = std::io::stderr().lock();
    write!(err, "{question} [y/N] ")?;
    err.flush()?;
    let mut answer = String::new();
    std::io::stdin().lock().read_line(&mut answer)?;
    if !std::io::stdin().is_terminal() {
        writeln!(err)?;
    }
    Ok(matches!(
        answer.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}
