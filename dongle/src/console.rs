//! Commands typed into the development serial port.

use heapless::Vec;

/// Starts every line the dongle prints. Lines starting with it are ignored on
/// input, so a terminal that echoes cannot loop the output back as commands.
pub const OUTPUT_PREFIX: u8 = b'#';

const MAX_LINE: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConsoleCommand {
    Help,
    Info,
    Reset,
    /// Restart without starting USB OTG, so the flasher can take over.
    Bootloader,
    Unknown,
}

/// Collects bytes into lines.
#[derive(Default)]
pub struct LineReader {
    line: Vec<u8, MAX_LINE>,
    overflowed: bool,
}

impl LineReader {
    pub const fn new() -> Self {
        Self {
            line: Vec::new(),
            overflowed: false,
        }
    }

    pub fn push(&mut self, byte: u8) -> Option<ConsoleCommand> {
        if byte != b'\r' && byte != b'\n' {
            // Keep the first byte of an overlong line, to recognize echoes.
            self.overflowed |= self.line.push(byte).is_err();
            return None;
        }
        let command = parse(&self.line, self.overflowed);
        self.line.clear();
        self.overflowed = false;
        command
    }
}

fn parse(line: &[u8], overflowed: bool) -> Option<ConsoleCommand> {
    let line = line.trim_ascii();
    if line.is_empty() || line.first() == Some(&OUTPUT_PREFIX) {
        return None;
    }
    if overflowed {
        return Some(ConsoleCommand::Unknown);
    }
    Some(match line {
        b"help" => ConsoleCommand::Help,
        b"info" => ConsoleCommand::Info,
        b"reset" => ConsoleCommand::Reset,
        b"bootloader" => ConsoleCommand::Bootloader,
        _ => ConsoleCommand::Unknown,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(input: &[u8]) -> std::vec::Vec<ConsoleCommand> {
        let mut reader = LineReader::new();
        input.iter().filter_map(|&b| reader.push(b)).collect()
    }

    #[test]
    fn commands_with_any_line_ending() {
        use ConsoleCommand::*;
        assert_eq!(
            run(b"help\ninfo\r\nreset\r bootloader \n"),
            [Help, Info, Reset, Bootloader]
        );
    }

    #[test]
    fn echoed_output_and_blank_lines_are_ignored() {
        assert!(
            run(b"\n\r\n# reset\n# a very long echoed log line that overflows the buffer\n")
                .is_empty()
        );
    }

    #[test]
    fn overlong_lines_are_not_commands() {
        let mut input = b"reset".to_vec();
        input.extend([b' '; 40]);
        input.extend(b"x\nreset\n");
        assert_eq!(
            run(&input),
            [ConsoleCommand::Unknown, ConsoleCommand::Reset]
        );
    }

    #[test]
    fn an_unfinished_line_does_nothing() {
        assert!(run(b"bootloader").is_empty());
    }
}
