//! Hand-rolled argument parsing: options that each appear once, one path, `--` ends the options.

use crate::Failure;

/// The options found and the one path.
pub struct Parsed {
    values: Vec<(&'static str, String)>,
    switches: Vec<&'static str>,
    /// The image path.
    pub path: String,
}

impl Parsed {
    /// The value of a value option.
    pub fn value(&self, name: &str) -> Option<&str> {
        self.values
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, v)| v.as_str())
    }

    /// Whether a switch was given.
    pub fn switch(&self, name: &str) -> bool {
        self.switches.contains(&name)
    }

    /// A decimal value option.
    pub fn number(&self, name: &str) -> Result<Option<u64>, Failure> {
        self.value(name)
            .map(|v| {
                v.parse()
                    .map_err(|_| Failure::usage("option needs a number"))
            })
            .transpose()
    }
}

/// Parse the arguments after the command name. `numbers` and `texts` take a value, `switches` none.
pub fn parse(
    args: &[String],
    numbers: &[&'static str],
    texts: &[&'static str],
    switches: &[&'static str],
) -> Result<Parsed, Failure> {
    let mut it = args.iter();
    let mut values: Vec<(&'static str, String)> = Vec::new();
    let mut set: Vec<&'static str> = Vec::new();
    let mut path: Option<String> = None;
    while let Some(arg) = it.next() {
        let arg = arg.as_str();
        if let Some(&name) = numbers.iter().chain(texts).find(|n| **n == arg) {
            if values.iter().any(|(n, _)| *n == name) {
                return Err(Failure::usage("repeated option"));
            }
            let number = numbers.contains(&name);
            let value = it
                .next()
                // A value that looks like an option is a forgotten value, not a file called `--force`;
                // a name that starts with dashes can be written `./--name`.
                .filter(|v| {
                    if number {
                        v.parse::<u64>().is_ok()
                    } else {
                        !v.starts_with("--")
                    }
                })
                .ok_or_else(|| {
                    Failure::usage(if number {
                        "option needs a number"
                    } else {
                        "option needs a value"
                    })
                })?;
            values.push((name, value.clone()));
        } else if let Some(&name) = switches.iter().find(|n| **n == arg) {
            if set.contains(&name) {
                return Err(Failure::usage("repeated option"));
            }
            set.push(name);
        } else if arg == "--" {
            let rest: Vec<&String> = it.by_ref().collect();
            if path.is_some() || rest.len() != 1 {
                return Err(Failure::usage("exactly one path expected"));
            }
            path = Some(rest[0].clone());
        } else if arg.starts_with("--") {
            return Err(Failure::usage("unknown option"));
        } else {
            if path.is_some() {
                return Err(Failure::usage("exactly one path expected"));
            }
            path = Some(arg.to_owned());
        }
    }
    let path = path.ok_or_else(|| Failure::usage("a path is required"))?;
    Ok(Parsed {
        values,
        switches: set,
        path,
    })
}
