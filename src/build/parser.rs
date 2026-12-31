//! Dockerfile lexer and instruction parser.

use super::types::{CommandSpec, DockerfileInstruction};
use super::vars::is_valid_var_name;

/// Parses a Dockerfile string into an ordered list of [`DockerfileInstruction`]s.
pub fn parse_dockerfile(text: &str) -> Result<Vec<DockerfileInstruction>, String> {
    let logical_lines = collect_logical_lines(text);
    let mut out = Vec::new();
    for (line_no, line) in logical_lines {
        let (kw, rest) = split_instruction(&line);
        let rest = rest.trim();
        if rest.is_empty() {
            return Err(format!(
                "Dockerfile line {line_no}: missing arguments for {kw}"
            ));
        }
        match kw.to_ascii_uppercase().as_str() {
            "ARG" => out.extend(parse_arg_instruction(rest, line_no)?),
            "FROM" => out.push(parse_from_instruction(rest, line_no)?),
            "WORKDIR" => out.push(DockerfileInstruction::Workdir(unquote_token(rest))),
            "ENV" => out.push(DockerfileInstruction::Env(parse_env_args(rest, line_no)?)),
            "USER" => out.push(DockerfileInstruction::User(unquote_token(rest))),
            "COPY" => out.push(parse_copy_args(rest, line_no)?),
            "RUN" => out.push(DockerfileInstruction::Run(parse_command_spec(rest)?)),
            "EXPOSE" => out.push(DockerfileInstruction::Expose(rest.to_owned())),
            "CMD" => out.push(DockerfileInstruction::Cmd(parse_command_spec(rest)?)),
            "ENTRYPOINT" => out.push(DockerfileInstruction::Entrypoint(parse_command_spec(rest)?)),
            "LABEL" | "VOLUME" | "STOPSIGNAL" | "SHELL" | "HEALTHCHECK" => {}
            other => {
                return Err(format!(
                    "Dockerfile line {line_no}: unsupported instruction '{other}'"
                ));
            }
        }
    }
    Ok(out)
}

fn collect_logical_lines(text: &str) -> Vec<(usize, String)> {
    let mut logical_lines: Vec<(usize, String)> = Vec::new();
    let mut acc = String::new();
    let mut start_line = 0usize;

    for (idx, raw) in text.lines().enumerate() {
        let trimmed_end = raw.trim_end_matches('\r');
        let trimmed = trimmed_end.trim();
        if acc.is_empty() {
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            start_line = idx + 1;
        } else if trimmed.starts_with('#') {
            continue;
        }
        if let Some(without_bs) = trimmed_end.strip_suffix('\\') {
            acc.push_str(without_bs.trim_end());
            acc.push(' ');
        } else {
            acc.push_str(trimmed);
            logical_lines.push((start_line, std::mem::take(&mut acc)));
        }
    }
    if !acc.trim().is_empty() {
        logical_lines.push((start_line, acc));
    }
    logical_lines
}

fn parse_arg_instruction(rest: &str, line_no: usize) -> Result<Vec<DockerfileInstruction>, String> {
    let words = tokenize_shell_words(rest);
    if words.is_empty() {
        return Err(format!("Dockerfile line {line_no}: empty ARG"));
    }
    let mut out = Vec::with_capacity(words.len());
    for word in words {
        let (name, default) = match word.split_once('=') {
            Some((k, v)) => (k.to_owned(), Some(v.to_owned())),
            None => (word, None),
        };
        if name.is_empty() || !is_valid_var_name(&name) {
            return Err(format!(
                "Dockerfile line {line_no}: invalid ARG name '{name}'"
            ));
        }
        out.push(DockerfileInstruction::Arg { name, default });
    }
    Ok(out)
}

fn parse_from_instruction(rest: &str, line_no: usize) -> Result<DockerfileInstruction, String> {
    let tokens: Vec<&str> = rest
        .split_whitespace()
        .filter(|tok| !tok.starts_with("--"))
        .collect();
    let Some(&image) = tokens.first() else {
        return Err(format!("Dockerfile line {line_no}: missing FROM image"));
    };
    let alias = match tokens.get(1) {
        None => None,
        Some(kw) if kw.eq_ignore_ascii_case("as") => {
            let Some(&name) = tokens.get(2) else {
                return Err(format!(
                    "Dockerfile line {line_no}: missing stage alias after AS"
                ));
            };
            if tokens.len() > 3 {
                return Err(format!(
                    "Dockerfile line {line_no}: unexpected trailing tokens in FROM"
                ));
            }
            Some(name.to_owned())
        }
        Some(other) => {
            return Err(format!(
                "Dockerfile line {line_no}: expected 'AS <stage>' in FROM, got '{other}'"
            ));
        }
    };
    Ok(DockerfileInstruction::From {
        image: image.to_owned(),
        alias,
    })
}

fn split_instruction(line: &str) -> (&str, &str) {
    match line.find(char::is_whitespace) {
        Some(pos) => (&line[..pos], &line[pos..]),
        None => (line, ""),
    }
}

fn unquote_token(s: &str) -> String {
    let t = s.trim();
    if t.len() >= 2
        && ((t.starts_with('"') && t.ends_with('"')) || (t.starts_with('\'') && t.ends_with('\'')))
    {
        t[1..t.len() - 1].to_owned()
    } else {
        t.to_owned()
    }
}

fn parse_command_spec(rest: &str) -> Result<CommandSpec, String> {
    let t = rest.trim();
    if t.starts_with('[') {
        let vec: Vec<String> = serde_json::from_str(t)
            .map_err(|e| format!("Invalid JSON exec-form command '{t}': {e}"))?;
        if vec.is_empty() {
            return Err("JSON exec-form command array cannot be empty".to_owned());
        }
        Ok(CommandSpec::Exec(vec))
    } else {
        Ok(CommandSpec::Shell(t.to_owned()))
    }
}

fn tokenize_shell_words(input: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\'' && !in_double {
            in_single = !in_single;
        } else if c == '"' && !in_single {
            in_double = !in_double;
        } else if c == '\\' && !in_single {
            if let Some(next) = chars.next() {
                cur.push(next);
            }
        } else if c.is_whitespace() && !in_single && !in_double {
            if !cur.is_empty() {
                words.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(c);
        }
    }
    if !cur.is_empty() {
        words.push(cur);
    }
    words
}

fn parse_env_args(rest: &str, line_no: usize) -> Result<Vec<(String, String)>, String> {
    let words = tokenize_shell_words(rest);
    if words.is_empty() {
        return Err(format!("Dockerfile line {line_no}: empty ENV"));
    }
    if words[0].contains('=') {
        let mut pairs = Vec::new();
        for w in words {
            let Some((k, v)) = w.split_once('=') else {
                return Err(format!(
                    "Dockerfile line {line_no}: expected KEY=VAL in ENV, got '{w}'"
                ));
            };
            if k.is_empty() {
                return Err(format!("Dockerfile line {line_no}: empty ENV key"));
            }
            pairs.push((k.to_owned(), v.to_owned()));
        }
        return Ok(pairs);
    }
    let (key, val) = split_instruction(rest);
    Ok(vec![(key.to_owned(), unquote_token(val.trim()))])
}

fn parse_copy_args(rest: &str, line_no: usize) -> Result<DockerfileInstruction, String> {
    let words: Vec<String> = if rest.trim().starts_with('[') {
        serde_json::from_str(rest.trim())
            .map_err(|e| format!("Dockerfile line {line_no}: invalid COPY JSON: {e}"))?
    } else {
        tokenize_shell_words(rest)
    };
    let mut from: Option<String> = None;
    let mut filtered: Vec<String> = Vec::new();
    for w in words {
        if let Some(val) = w.strip_prefix("--from=") {
            if val.is_empty() {
                return Err(format!(
                    "Dockerfile line {line_no}: empty --from= value in COPY"
                ));
            }
            from = Some(val.to_owned());
        } else if !w.starts_with("--") {
            filtered.push(w);
        }
    }
    if filtered.len() < 2 {
        return Err(format!(
            "Dockerfile line {line_no}: COPY requires at least <src> <dst>"
        ));
    }
    let Some((dst, srcs)) = filtered.split_last() else {
        return Err(format!("Dockerfile line {line_no}: invalid COPY"));
    };
    Ok(DockerfileInstruction::Copy {
        from,
        srcs: srcs.to_vec(),
        dst: dst.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_dockerfile_instructions_and_continuations() {
        let df = r#"
# Demo Dockerfile
ARG APP_VER=1.0.0
FROM alpine:latest AS builder
ARG APP_VER
WORKDIR /app
ENV APP_NAME=whpx-demo \
    APP_ENV=test
ENV LEGACY_VAR hello world
USER nobody
COPY --from=0 app.txt /app/
RUN echo "built" > /app/stamp.txt && \
    chmod 644 /app/stamp.txt
EXPOSE 8080
ENTRYPOINT ["/bin/sh", "-c"]
CMD ["cat /app/app.txt /app/stamp.txt"]
"#;
        let parsed = parse_dockerfile(df).unwrap();
        assert_eq!(parsed.len(), 12);
        assert_eq!(
            parsed[0],
            DockerfileInstruction::Arg {
                name: "APP_VER".to_owned(),
                default: Some("1.0.0".to_owned()),
            }
        );
        assert_eq!(
            parsed[1],
            DockerfileInstruction::From {
                image: "alpine:latest".to_owned(),
                alias: Some("builder".to_owned()),
            }
        );
        assert_eq!(
            parsed[2],
            DockerfileInstruction::Arg {
                name: "APP_VER".to_owned(),
                default: None,
            }
        );
        assert_eq!(parsed[3], DockerfileInstruction::Workdir("/app".to_owned()));
        assert_eq!(
            parsed[4],
            DockerfileInstruction::Env(vec![
                ("APP_NAME".to_owned(), "whpx-demo".to_owned()),
                ("APP_ENV".to_owned(), "test".to_owned())
            ])
        );
        assert_eq!(
            parsed[5],
            DockerfileInstruction::Env(vec![("LEGACY_VAR".to_owned(), "hello world".to_owned())])
        );
        assert_eq!(parsed[6], DockerfileInstruction::User("nobody".to_owned()));
        assert_eq!(
            parsed[7],
            DockerfileInstruction::Copy {
                from: Some("0".to_owned()),
                srcs: vec!["app.txt".to_owned()],
                dst: "/app/".to_owned(),
            }
        );
        assert!(matches!(
            parsed[8],
            DockerfileInstruction::Run(CommandSpec::Shell(_))
        ));
        assert_eq!(parsed[9], DockerfileInstruction::Expose("8080".to_owned()));
        assert_eq!(
            parsed[10],
            DockerfileInstruction::Entrypoint(CommandSpec::Exec(vec![
                "/bin/sh".to_owned(),
                "-c".to_owned()
            ]))
        );
        assert_eq!(
            parsed[11],
            DockerfileInstruction::Cmd(CommandSpec::Exec(vec![
                "cat /app/app.txt /app/stamp.txt".to_owned()
            ]))
        );
    }

    #[test]
    fn accepts_shell_and_healthcheck_instructions() {
        let df = r#"
FROM alpine:latest
SHELL ["/bin/sh", "-c"]
HEALTHCHECK --interval=30s --timeout=3s CMD wget -qO- http://localhost/ || exit 1
HEALTHCHECK NONE
CMD ["echo", "ok"]
"#;
        let parsed = parse_dockerfile(df).unwrap();
        assert_eq!(parsed.len(), 2);
        assert!(matches!(parsed[0], DockerfileInstruction::From { .. }));
        assert!(matches!(parsed[1], DockerfileInstruction::Cmd(_)));
    }
}
