use std::{
    io::{self, Write},
    process::{Command, Stdio},
};

use crossterm::{clipboard::CopyToClipboard, execute};

enum Operation {
    Copy,
    Paste,
}

pub(super) fn copy(text: &str) -> io::Result<&'static str> {
    if let Some(mut command) = local_command(Operation::Copy)
        && write_to(&mut command, text).is_ok()
    {
        return Ok("Copied to clipboard");
    }

    execute!(io::stdout(), CopyToClipboard::to_clipboard_from(text))?;
    Ok("Copy sent to terminal")
}

pub(super) fn paste() -> io::Result<String> {
    let mut command = local_command(Operation::Paste).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::Unsupported,
            "use your terminal's Paste command",
        )
    })?;
    let output = command
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()?;
    if !output.status.success() {
        return Err(io::Error::other("clipboard reader failed"));
    }
    String::from_utf8(output.stdout).map_err(io::Error::other)
}

fn write_to(command: &mut Command, text: &str) -> io::Result<()> {
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let write = child
        .stdin
        .take()
        .expect("clipboard writer stdin is piped")
        .write_all(text.as_bytes());
    let status = child.wait()?;
    write?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other("clipboard writer failed"))
    }
}

fn local_command(operation: Operation) -> Option<Command> {
    if std::env::var_os("SSH_CONNECTION").is_some() || std::env::var_os("TMUX").is_some() {
        return None;
    }
    platform_command(operation)
}

#[cfg(target_os = "macos")]
fn platform_command(operation: Operation) -> Option<Command> {
    let mut command = Command::new(match operation {
        Operation::Copy => "/usr/bin/pbcopy",
        Operation::Paste => "/usr/bin/pbpaste",
    });
    command.env("LC_CTYPE", "UTF-8").env_remove("LC_ALL");
    Some(command)
}

#[cfg(windows)]
fn platform_command(operation: Operation) -> Option<Command> {
    let script = match operation {
        Operation::Copy => concat!(
            "[Console]::InputEncoding = [System.Text.UTF8Encoding]::new($false); ",
            "Set-Clipboard -Value ([Console]::In.ReadToEnd()) -ErrorAction Stop"
        ),
        Operation::Paste => concat!(
            "[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false); ",
            "[Console]::Write([string](Get-Clipboard -Raw -ErrorAction Stop))"
        ),
    };
    let executable = std::path::PathBuf::from(std::env::var_os("SystemRoot")?)
        .join("System32")
        .join("WindowsPowerShell")
        .join("v1.0")
        .join("powershell.exe");
    let mut command = Command::new(executable);
    command.args(["-NoProfile", "-NonInteractive", "-Command", script]);
    Some(command)
}

#[cfg(not(any(target_os = "macos", windows)))]
fn platform_command(_operation: Operation) -> Option<Command> {
    None
}
