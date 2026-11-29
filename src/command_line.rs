#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct CommandLine {
    pub(crate) background: bool,
    pub(crate) open: bool,
    pub(crate) exit: bool,
    pub(crate) connect: Vec<String>,
    pub(crate) disconnect: Vec<Option<String>>,
}

impl CommandLine {
    pub(crate) fn parse(args: &[String]) -> Self {
        let mut cmd = Self::default();
        let mut args = args.iter().peekable();
        while let Some(arg) = args.next() {
            let mut value = || args.next_if(|v| !v.starts_with("--")).cloned();
            match arg.to_ascii_lowercase().as_str() {
                "--background" => cmd.background = true,
                "--open" => cmd.open = true,
                "--exit" => cmd.exit = true,
                "--connect" => cmd.connect.extend(value()),
                "--disconnect" => cmd.disconnect.push(value()),
                _ => {}
            }
        }
        cmd
    }

    pub(crate) fn should_open(&self, redirected: bool) -> bool {
        self.open
            || (redirected
                && !self.background
                && !self.exit
                && self.connect.is_empty()
                && self.disconnect.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> CommandLine {
        CommandLine::parse(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn preserves_optional_targets_and_switch_boundaries() {
        let cmd = parse(&[
            "--CONNECT",
            "vivo X200",
            "--ignored",
            "--disconnect",
            "--connect",
            "--disconnect",
            "手机",
            "--connect",
            "",
        ]);
        assert_eq!(cmd.connect, ["vivo X200", ""]);
        assert_eq!(cmd.disconnect, [None, Some("手机".into())]);
    }

    #[test]
    fn stays_in_the_tray_until_an_explicit_or_redirected_open() {
        assert!(!parse(&["--background"]).should_open(false));
        assert!(!parse(&["--background"]).should_open(true));
        assert!(!parse(&[]).should_open(false));
        assert!(parse(&[]).should_open(true));
        assert!(parse(&["--open"]).should_open(false));
        assert!(!parse(&["--connect", "Phone"]).should_open(true));
        assert!(parse(&["--exit", "--open"]).should_open(false));
    }
}
