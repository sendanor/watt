//! Parse only the project job forms of `watt build`. The broker checks
//! project access, file paths and artifact identities on every request.
use super::broker::Request;
use anyhow::{bail, ensure, Context, Result};
use std::collections::BTreeMap;

pub(super) fn parse(args: &[String]) -> Result<Option<Request>> {
    let Some((verb, rest)) = args.split_first() else {
        return Ok(None);
    };
    // A source file may literally be called "submit" or "artifact".
    // Let the existing CLI validate ordinary output and proof options.
    if rest
        .iter()
        .take_while(|s| *s != "--")
        .any(|s| s == "--help" || s == "-h")
    {
        return Ok(None);
    }
    let (action, rest) = match verb.as_str() {
        "submit" | "status" | "cancel" | "result" => ("", rest),
        "artifact" => match rest.split_first() {
            Some((action, args)) if !action.starts_with('-') => (action.as_str(), args),
            _ => return Ok(None),
        },
        _ => return Ok(None),
    };
    // A selector must be a job option. After a file name, the value
    // of an ordinary --root or --claims option can literally be --job.
    let mut keys = rest.iter();
    let mut selected = false;
    while let Some(key) = keys.next() {
        match key.as_str() {
            "--source" | "--recipe" | "--job" => {
                selected = true;
                break;
            }
            "--artifact" | "--offset" | "--length" | "--destination" if verb == "artifact" => {
                keys.next();
            }
            s if verb == "artifact" && s.starts_with("--destination=") => {}
            _ => break,
        }
    }
    if !selected {
        return Ok(None);
    }
    let allowed: &[&str] = match (verb.as_str(), action) {
        ("submit", _) => &["--source", "--recipe"],
        ("artifact", "get") => &["--job", "--artifact", "--offset", "--length"],
        ("artifact", "pull") => &["--job", "--artifact", "--destination"],
        _ => &["--job"],
    };
    let mut fields = BTreeMap::new();
    let mut args = rest.iter();
    while let Some(word) = args.next() {
        // An attached value also represents files such as "--result.wasm"
        // or "-o" without interpreting a second command-line option.
        let (key, value) = if let Some(value) = word.strip_prefix("--destination=") {
            ("--destination", value)
        } else {
            let key = word.as_str();
            let value = args
                .next()
                .filter(|s| {
                    !s.starts_with('-')
                        || (key == "--source" && (s.ends_with(".watt") || s.ends_with(".wat")))
                        || (key == "--destination" && !s.starts_with("--") && *s != "-o")
                })
                .with_context(|| format!("missing value for {key}"))?;
            (key, value.as_str())
        };
        ensure!(allowed.contains(&key), "unexpected argument {key:?}");
        ensure!(!value.is_empty(), "missing value for {key}");
        ensure!(!value.contains(char::is_control), "invalid value for {key}");
        ensure!(
            fields.insert(key, value).is_none(),
            "duplicate argument {key}"
        );
    }
    // The two frontends use exactly the same named operations and typed
    // arguments. Only the CLI has to decode decimal words first.
    let tool = match (verb.as_str(), action) {
        ("submit", _) => "build_submit",
        ("status", _) => "build_status",
        ("cancel", _) => "build_cancel",
        ("result", _) => "build_result",
        ("artifact", "list") => "build_artifact_list",
        ("artifact", "get") => "build_artifact_get",
        ("artifact", "pull") => "build_artifact_pull",
        _ => bail!("expected artifact list, get or pull"),
    };
    let mut args = serde_json::Map::new();
    for (flag, value) in fields {
        let v = if matches!(flag, "--length" | "--offset") {
            ensure!(
                value.bytes().all(|b| b.is_ascii_digit()),
                "expected unsigned decimal {flag}"
            );
            serde_json::Value::from(
                value
                    .parse::<u64>()
                    .with_context(|| format!("invalid {flag}"))?,
            )
        } else {
            serde_json::Value::from(value)
        };
        args.insert(flag[2..].to_owned(), v);
    }
    super::tools::request(tool, serde_json::Value::Object(args)).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build_jobs::{broker::CHUNK_BYTES, Recipe};

    fn request(words: &str) -> Result<Option<Request>> {
        parse(&words.split(' ').map(str::to_owned).collect::<Vec<_>>())
    }

    #[test]
    fn ordinary_builds_and_help_never_issue_job_requests() -> Result<()> {
        assert!(parse(&[])?.is_none());
        for name in ["submit", "status", "cancel", "result", "artifact", "WATTLE"] {
            for options in [
                "-o result",
                "--root src -o out",
                "--root --job -o out",
                "--claims --source -o out",
                "--compare --recipe -o out",
                "--certificate --job -o out",
                "--no-cache -o out",
                "--require-verified --certificate file -o out",
                "--help",
            ] {
                assert!(request(&format!("{name} {options}"))?.is_none());
            }
        }
        for args in [
            "submit",
            "status",
            "cancel",
            "result",
            "artifact",
            "artifact submit",
            "file.wat",
            "--root here status -o there",
            "artifact get -h",
        ] {
            assert!(request(args)?.is_none());
        }
        Ok(())
    }

    #[test]
    fn maps_typed_recipes_and_job_queries() -> Result<()> {
        for name in ["-o", "--result.wasm", "--help"] {
            for cmd in [
                format!("artifact pull --job a --artifact stdout --destination={name}"),
                format!("artifact pull --destination={name} --job a --artifact stdout"),
                format!("artifact pull --artifact stdout --destination={name} --job a"),
            ] {
                assert!(
                    matches!(request(&cmd)?,Some(Request::Pull{destination,..}) if destination==name)
                );
            }
        }
        let args = ["submit", "--source", "my app.watt", "--recipe", "test"].map(str::to_owned);
        assert!(matches!(parse(&args)?,Some(Request::Submit{entry,..}) if entry=="my app.watt"));
        assert!(matches!(request("submit --source -x.wat --recipe test")?,
            Some(Request::Submit { recipe:Recipe::Test,entry }) if entry=="-x.wat"));
        assert!(matches!(request("submit --source a.watt --recipe build")?,
            Some(Request::Submit {recipe: Recipe::Build, entry}) if entry == "a.watt"));
        assert!(
            matches!(request("submit --recipe test --source lib/λ.wat")?,
            Some(Request::Submit {recipe: Recipe::Test, entry}) if entry == "lib/λ.wat")
        );
        assert!(
            matches!(request("submit --source suite.wasm --recipe test")?,
            Some(Request::Submit {recipe: Recipe::Test, entry}) if entry == "suite.wasm")
        );
        assert!(matches!(request("status --job a")?, Some(Request::Status {job}) if job=="a"));
        assert!(matches!(request("cancel --job b")?, Some(Request::Cancel {job}) if job=="b"));
        assert!(matches!(request("result --job c")?, Some(Request::Result {job}) if job=="c"));
        assert!(matches!(request("artifact list --job d")?, Some(Request::List {job}) if job=="d"));
        assert!(
            matches!(request("artifact pull --destination file --artifact stdout --job e")?,
            Some(Request::Pull {job,artifact,destination}) if job=="e" && artifact=="stdout" && destination=="file")
        );
        Ok(())
    }

    #[test]
    fn get_defaults_and_explicit_bounds_are_independent() -> Result<()> {
        for (extra, start, size) in [
            ("", 0, CHUNK_BYTES),
            (" --length 1", 0, 1),
            (" --offset 9", 9, CHUNK_BYTES),
            (
                " --length 65536 --offset 18446744073709551615",
                u64::MAX,
                CHUNK_BYTES,
            ),
        ] {
            assert!(
                matches!(request(&format!("artifact get --job a --artifact stderr{extra}"))?,
                Some(Request::Get {job,artifact,offset,length}) if job=="a" && artifact=="stderr" && offset==start && length==size)
            );
        }
        Ok(())
    }

    #[test]
    fn invalid_options_and_ranges_do_not_fall_back_to_file_builds() {
        for args in [
            "submit --source main.watt --require-verified",
            "submit --recipe build --source x --socket endpoint",
            "submit --source x",
            "submit --recipe build",
            "submit --source x --recipe run",
            "submit --source x --recipe build -o out",
            "submit --source x --recipe test --source y",
            "submit --recipe --source a",
            "status --job",
            "status --job a --job b",
            "status --job ",
            "cancel --job a\nb",
            "result --job a --socket s",
            "submit --source ../escape.watt --recipe build",
            "submit --source suite.wasm --recipe build",
            "submit --source ./suite.wasm --recipe test",
            "submit --source lib/suite.wasm --recipe test",
            "submit --source other.wasm --recipe test",
            "submit --source suite.wasm --recipe test --target target.wasm",
            "artifact pull --job a --artifact stdout --destination ../output",
            "artifact submit --source x --recipe build",
            "artifact list --job a --artifact b",
            "artifact pull --job a --artifact stdout",
            "artifact get --job a",
            "artifact pull --job a --artifact stdout --destination o --length 1",
        ] {
            assert!(request(args).is_err(), "{args}");
        }
        for args in [
            "--length 0",
            "--length 65537",
            "--length 4294967297",
            "--offset -1",
            "--offset +1",
            "--offset 18446744073709551616",
            "--length 1 --length 2",
            "--destination file",
        ] {
            assert!(
                request(&format!("artifact get --job id --artifact stdout {args}")).is_err(),
                "{args}"
            );
        }
    }
}
