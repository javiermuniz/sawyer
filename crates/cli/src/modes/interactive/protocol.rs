use std::io::{self, BufRead, IsTerminal, Write};

pub(super) const OPTIONS: [&str; 3] = [
    "openai-completions",
    "openai-responses",
    "anthropic-messages",
];

pub(crate) fn prompt_startup(model: &str) -> io::Result<&'static str> {
    let stdin = io::stdin();
    if !stdin.is_terminal() {
        return Err(io::Error::other(
            "no terminal for protocol selection; specify --api",
        ));
    }
    prompt(model, stdin.lock(), io::stderr().lock())
}

fn prompt(
    model: &str,
    mut input: impl BufRead,
    mut output: impl Write,
) -> io::Result<&'static str> {
    writeln!(output, "Choose the API protocol for {model:?}:")?;
    for (index, option) in OPTIONS.iter().enumerate() {
        writeln!(output, "  {}. {option}", index + 1)?;
    }
    loop {
        write!(output, "Protocol [1-3] (Enter to cancel): ")?;
        output.flush()?;
        let mut answer = String::new();
        input.read_line(&mut answer)?;
        match answer.trim() {
            "" => return Err(io::Error::other("protocol selection canceled")),
            "1" => return Ok(OPTIONS[0]),
            "2" => return Ok(OPTIONS[1]),
            "3" => return Ok(OPTIONS[2]),
            _ => writeln!(output, "Choose 1, 2, or 3.")?,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_protocol_requires_an_explicit_choice() {
        let mut output = Vec::new();
        assert_eq!(
            prompt("fixture", &b"bad\n3\n"[..], &mut output).unwrap(),
            OPTIONS[2]
        );
        assert!(prompt("fixture", io::empty(), output).is_err());
    }
}
