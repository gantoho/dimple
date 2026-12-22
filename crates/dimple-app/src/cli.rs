//! Fixed command-line surface for the desktop shell.

use thiserror::Error;

use dimple_win::single_instance::{
    COMMAND_CAPTURE, COMMAND_PIN_CLIPBOARD, COMMAND_SETTINGS, COMMAND_SHOW, COMMAND_SHUTDOWN,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartupCommand {
    Show,
    Capture,
    Settings,
    PinClipboard,
    /// Internal flag used by the current-user Run entry; starts without showing
    /// the control window unless the tray cannot be installed.
    Background,
    /// Internal installer/uninstaller command: ask a running instance to exit
    /// cleanly, or exit immediately when no instance is running.
    Shutdown,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum CliError {
    #[error("未知参数：{0}")]
    Unknown(String),
    #[error("一次只能指定一个命令参数")]
    Multiple,
}

impl StartupCommand {
    pub fn parse(args: impl IntoIterator<Item = String>) -> Result<Self, CliError> {
        let mut command = None;
        for argument in args {
            let parsed = match argument.as_str() {
                "--capture" => Self::Capture,
                "--settings" => Self::Settings,
                "--pin-clipboard" => Self::PinClipboard,
                "--autostart" => Self::Background,
                "--shutdown" => Self::Shutdown,
                _ => return Err(CliError::Unknown(argument)),
            };
            if command.is_some() {
                return Err(CliError::Multiple);
            }
            command = Some(parsed);
        }
        Ok(command.unwrap_or(Self::Show))
    }

    /// The fixed command sent to an already-running first instance. The
    /// internal background flag is not forwarded.
    pub fn forwarded_command(self) -> Option<u32> {
        match self {
            Self::Show => Some(COMMAND_SHOW),
            Self::Capture => Some(COMMAND_CAPTURE),
            Self::Settings => Some(COMMAND_SETTINGS),
            Self::PinClipboard => Some(COMMAND_PIN_CLIPBOARD),
            Self::Background => None,
            Self::Shutdown => Some(COMMAND_SHUTDOWN),
        }
    }

    pub fn starts_hidden(self) -> bool {
        matches!(self, Self::Background)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<StartupCommand, CliError> {
        StartupCommand::parse(args.iter().map(|arg| (*arg).to_owned()))
    }

    #[test]
    fn default_is_show_and_flags_map_to_fixed_commands() {
        assert_eq!(parse(&[]), Ok(StartupCommand::Show));
        assert_eq!(parse(&["--capture"]), Ok(StartupCommand::Capture));
        assert_eq!(parse(&["--settings"]), Ok(StartupCommand::Settings));
        assert_eq!(
            parse(&["--pin-clipboard"]),
            Ok(StartupCommand::PinClipboard)
        );
        assert_eq!(parse(&["--autostart"]), Ok(StartupCommand::Background));
        assert_eq!(parse(&["--shutdown"]), Ok(StartupCommand::Shutdown));
    }

    #[test]
    fn rejects_unknown_and_multiple_flags() {
        assert!(matches!(
            parse(&["--script", "x"]),
            Err(CliError::Unknown(_))
        ));
        assert_eq!(parse(&["--capture", "--settings"]), Err(CliError::Multiple));
    }

    #[test]
    fn background_flag_is_not_forwarded() {
        assert_eq!(StartupCommand::Background.forwarded_command(), None);
        assert!(StartupCommand::Background.starts_hidden());
        assert_eq!(
            StartupCommand::Shutdown.forwarded_command(),
            Some(dimple_win::single_instance::COMMAND_SHUTDOWN)
        );
        assert!(!StartupCommand::Shutdown.starts_hidden());
        assert_eq!(
            StartupCommand::Show.forwarded_command(),
            Some(dimple_win::single_instance::COMMAND_SHOW)
        );
    }
}
