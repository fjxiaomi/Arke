// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Windows Terminal's command line. It splits its arguments into commands at each `;`, also inside
//! quotes: for a folder called `a;b` it would open `a` and run `b` beside it. `\;` is a plain
//! semicolon to it.

use std::ffi::OsString;
use std::path::Path;

/// The names Windows Terminal is started by, without `.exe`: its alias and its own.
const NAMES: [&str; 2] = ["wt", "windowsterminal"];

/// Whether `program`, a path or a name alone, is Windows Terminal.
fn is_windows_terminal(program: &Path) -> bool {
    let program = program.to_string_lossy().to_ascii_lowercase();
    let name = program.rsplit(['\\', '/']).next().unwrap_or_default();
    // Elsewhere these names are other programs', which take a backslash for one.
    cfg!(windows) && NAMES.contains(&name.strip_suffix(".exe").unwrap_or(name))
}

/// `text` for Windows Terminal's command line, with every `;` in it one of the text.
pub fn escaped(text: &str) -> String {
    text.replace(';', "\\;")
}

/// `text`, one or more paths as they are written on a command line, for `program`: as it is, but
/// [`escaped`] when that is Windows Terminal. What the user wrote around the paths doesn't go
/// through here: a `;` there is theirs.
pub fn argument(program: &Path, text: OsString) -> OsString {
    if text.as_encoded_bytes().contains(&b';') && is_windows_terminal(program) {
        escaped(&text.to_string_lossy()).into()
    } else {
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg_attr(not(windows), ignore = "Windows' terminal")]
    fn only_windows_terminal_gets_its_semicolons_escaped() {
        let given = |program: &str| argument(Path::new(program), r#""C:\a;b c;d""#.into());
        for program in [
            "wt",
            "WT.exe",
            "WindowsTerminal.exe",
            r"C:\Users\me\AppData\Local\Microsoft\WindowsApps\wt.exe",
        ] {
            assert_eq!(given(program), r#""C:\a\;b c\;d""#, "{program}");
        }
        for program in ["wtf", "wt.cmd", r"C:\wt\code.exe", ""] {
            assert_eq!(given(program), r#""C:\a;b c;d""#, "{program}");
        }
    }
}
