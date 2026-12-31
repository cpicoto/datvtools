// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

//! Arguments typed as one line of text, and shown as one.

/// Splits a line into arguments at white space. Single or double quotes keep white space
/// together; a backslash is an ordinary character, as in Windows paths.
pub fn split(line: &str) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    let mut current: Option<String> = None;
    let mut quote: Option<char> = None;
    for c in line.chars() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => current.get_or_insert_default().push(c),
            None if c == '"' || c == '\'' => {
                quote = Some(c);
                // so that "" is an (empty) argument
                current.get_or_insert_default();
            }
            None if c.is_whitespace() => out.extend(current.take()),
            None => current.get_or_insert_default().push(c),
        }
    }
    if let Some(q) = quote {
        return Err(format!(
            "the arguments have an opening {q} without a closing one"
        ));
    }
    out.extend(current);
    Ok(out)
}

/// One line for people to read or copy; [`split`] gives the same arguments back, unless one
/// holds both kinds of quote.
pub fn join<'a>(args: impl IntoIterator<Item = &'a str>) -> String {
    let quoted = |a: &str| {
        if a.contains('"') {
            format!("'{a}'")
        } else if a.is_empty() || a.contains(|c: char| c.is_whitespace() || c == '\'') {
            format!("\"{a}\"")
        } else {
            a.to_owned()
        }
    };
    args.into_iter().map(quoted).collect::<Vec<_>>().join(" ")
}

/// Whether `flag` is among `args`, as `--flag value` or `--flag=value`.
pub fn has(args: &[String], flag: &str) -> bool {
    args.iter().any(|a| {
        a.strip_prefix(flag)
            .is_some_and(|r| r.is_empty() || r.starts_with('='))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_and_joins() {
        for (line, args) in [
            ("", vec![]),
            (
                "  --freq 435.25\t--bw=2 ",
                vec!["--freq", "435.25", "--bw=2"],
            ),
            (
                r#"--ts-out "C:\My files\a.ts""#,
                vec!["--ts-out", r"C:\My files\a.ts"],
            ),
            (
                r#"--serial "" 'a "b" c'"#,
                vec!["--serial", "", r#"a "b" c"#],
            ),
            ("a\"b c\"d", vec!["ab cd"]),
        ] {
            let got = split(line).expect(line);
            assert_eq!(got, args, "{line}");
            let joined = join(got.iter().map(String::as_str));
            assert_eq!(split(&joined).expect(&joined), args, "{joined}");
        }
        assert!(split("--ts-out \"a b").is_err());
    }

    #[test]
    fn finds_a_flag() {
        let args = ["--serial=12", "--status-ms", "5"].map(String::from);
        assert!(has(&args, "--serial"));
        assert!(has(&args, "--status-ms"));
        assert!(!has(&args, "--status"));
    }
}
