//! Compile only the reviewed public manifest into the CLI. Never walk the
//! developer's checkout at runtime or bundle untracked local files.
use crate::disk::Disk;
use anyhow::{bail, ensure, Context, Result};
use std::fs;
use std::io::Write;
use std::path::Path;

// Only maintainers can register an organization. Its slug is reserved across
// all projects. Never infer ownership from a user-controlled disk path.
#[derive(serde::Serialize)]
struct Organization {
    id: &'static str,
    owner: &'static str,
    projects: &'static [Project],
}

#[derive(serde::Serialize)]
struct Project {
    id: &'static str,
    files: &'static [(&'static str, &'static str)],
}

macro_rules! project {
    ($id:literal, $($path:literal),* $(,)?) => {
        Project {
            id: $id,
            files: &[$(($path, include_str!(concat!("../", $id, "/", $path)))),*],
        }
    };
}

const ORGANIZATIONS: &[Organization] = &[Organization {
    id: "watt",
    owner: "Sendanor",
    projects: &[
        project!(
            "bootstrap",
            "compiler.watt",
            "shell.watt",
            "source.watt",
            "tools.watt",
        ),
        project!(
            "examples",
            "agent/checks.watt",
            "agent/math.watt",
            "ask.watt",
            "bytes.watt",
            "compat/aliases.watt",
            "compat/bindings.watt",
            "compat/bulk.wat",
            "compat/control.wat",
            "compat/dispatch.wat",
            "compat/floats.wat",
            "compat/library.watt",
            "compat/linked-pair.watt",
            "compat/multivalue.wat",
            "compat/native.wat",
            "compat/numeric.wat",
            "compat/pairs.watt",
            "compat/reexport.watt",
            "compat/report.watt",
            "compat/segments.wat",
            "compat/text.wat",
            "compat/type-only.watt",
            "contracts/clamp-tests.watt",
            "contracts/clamp.watt",
            "contracts/divide.watt",
            "contracts/faulty.watt",
            "contracts/numbers.watt",
            "contracts/percentage-tests.watt",
            "contracts/percentage.watt",
            "hello-wasi.wat",
            "hello.wat",
            "link/lib/math.watt",
            "link/src/main.watt",
            "measure/profile.watt",
            "measure/square-bench.watt",
            "measure/square.watt",
            "proof/identity-spec.watt",
            "proof/identity.wat",
            "proof/increment.wat",
            "proof/inline.watt",
            "source/docs.watt",
            "source/edit.watt",
            "source/macro.watt",
            "source/main.wat",
            "source/pipeline.watt",
            "square/a.wat",
            "square/b.wat",
            "square/bad.wat",
            "square/square.watt",
            "types/branches.watt",
            "types/generics.watt",
            "types/identity.watt",
            "types/immutable.watt",
            "types/interfaces.watt",
            "types/link.watt",
            "types/points.watt",
            "types/records.watt",
        ),
    ],
}];

fn sources() -> Vec<(String, &'static str)> {
    let mut files = Vec::new();
    for org in ORGANIZATIONS {
        for project in org.projects {
            for (file, source) in project.files {
                files.push((format!("{}/{}/{file}", org.id, project.id), *source));
            }
        }
    }
    files
}

fn selection(name: &str) -> Result<Vec<(String, &'static str)>> {
    let prefix = format!("{}/", name.trim_end_matches('/'));
    ensure!(prefix.matches('/').count() >= 2, "choose a project");
    let files: Vec<_> = sources()
        .into_iter()
        .filter(|(path, _)| path == name || path.starts_with(&prefix))
        .collect();
    ensure!(!files.is_empty(), "unknown library path");

    Ok(files)
}

// A shell can access only its mounted disk. In particular, never forward
// --disk or a host installation path supplied by a guest.
pub fn mounted(disk: &mut Disk, args: &[String]) -> Result<()> {
    match args {
        [op, name] if op == "install" => {
            let files = selection(name)?;
            let mut next = disk.clone();
            for (name, source) in files {
                ensure!(!next.exists(&name), "already exists: {name}");
                next.insert(&name, source.as_bytes().to_vec())?;
            }
            *disk = next;
            Ok(())
        }
        [op, ..]
            if matches!(
                op.as_str(),
                "orgs" | "projects" | "list" | "search" | "show"
            ) =>
        {
            cli(args)
        }
        _ => bail!("expected a mounted library operation"),
    }
}

// TODO(portability): Move catalog filtering and extraction into a WATT
// command backed by a read-only source mount and a writable workspace.
pub fn cli(args: &[String]) -> Result<()> {
    match args {
        [op] if op == "export" => println!("{}", serde_json::to_string(&ORGANIZATIONS)?),
        [op] if op == "orgs" => {
            for org in ORGANIZATIONS {
                println!("{}  {}", org.id, org.owner);
            }
        }
        [op, args @ ..] if op == "projects" && args.len() <= 1 => {
            for org in ORGANIZATIONS {
                if args.first().is_none_or(|id| id == org.id) {
                    for project in org.projects {
                        println!("{}/{}", org.id, project.id);
                    }
                }
            }
        }
        [op] if op == "list" => list(""),
        [op, query] if op == "search" || op == "list" => list(query),
        [op, name] if op == "show" => {
            let (_, source) = sources()
                .into_iter()
                .find(|(path, _)| path == name)
                .context("unknown library file")?;
            print!("{source}");
        }
        [op, name, options @ ..] if op == "install" => {
            let mut disk = match options {
                [] => None,
                [flag, path] if flag == "--disk" => Some(Disk::open(Path::new(path))?),
                _ => bail!("expected --disk DISK"),
            };
            let files = selection(name)?;
            for (path, _) in &files {
                if let Some(disk) = &disk {
                    ensure!(!disk.exists(path), "already exists: {path}");
                } else {
                    let file = Path::new(path);
                    ensure!(!file.try_exists()?, "already exists: {path}");
                    for dir in file.ancestors().skip(1) {
                        ensure!(!dir.is_symlink(), "refusing library directory alias");
                    }
                }
            }
            for (path, source) in &files {
                if let Some(disk) = &mut disk {
                    disk.insert(path, source.as_bytes().to_vec())?;
                } else {
                    fs::create_dir_all(Path::new(path).parent().unwrap())?;
                    fs::File::create_new(path)?.write_all(source.as_bytes())?;
                }
            }
            if let Some(disk) = disk {
                disk.publish()?;
            }
            println!("Installed {} file(s) under {name}", files.len());
        }
        _ => bail!("expected library orgs, projects, list, search, show, export or install"),
    }
    Ok(())
}

fn list(query: &str) {
    let query = query.to_lowercase();
    for (name, source) in sources() {
        if name.contains(&query) || source.to_lowercase().contains(&query) {
            println!("{name}");
        }
    }
}
