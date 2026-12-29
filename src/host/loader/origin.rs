//! A shell can request any launch vector. Bind policy to the compiler that
//! actually ran and the exact files it produced, never to a guest assertion.
use super::Disk;
use crate::host::{bundled_compiler, bundled_tool, policy};
use anyhow::Result;
use sha2::{Digest, Sha256};

struct File {
    path: String,
    digest: [u8; 32],
}

impl File {
    fn pin(disk: &Disk, path: &str) -> Option<Self> {
        Some(Self {
            path: path.into(),
            digest: Sha256::digest(disk.get(path).ok()?).into(),
        })
    }

    fn matches(&self, disk: &Disk, path: &str) -> bool {
        self.path == path
            && disk.get(path).is_ok_and(|bytes| {
                let digest: [u8; 32] = Sha256::digest(bytes).into();
                self.digest == digest
            })
    }
}

pub(super) struct Product {
    compiler: File,
    source: File,
    implementation: File,
    suite: Option<File>,
    cover: Option<File>,
    temporary: bool,
    // Only the separate target verb checks for custom-section collisions.
    policy_target: bool,
}

impl Product {
    // Explicit coverage of a published pair starts a new scratch snapshot.
    // A previous scratch transaction must never follow it into that copy.
    pub(super) fn into_scratch(mut self) -> Option<Self> {
        if self.temporary {
            return None;
        }
        self.temporary = true;
        Some(self)
    }

    // Called only after a successful launch. Read executable identity from
    // the input snapshot so a child cannot vouch for itself by writing it.
    pub(super) fn after(
        previous: Option<Self>,
        args: &[String],
        temporary: bool,
        input: &Disk,
        output: &Disk,
    ) -> Option<Self> {
        let [compiler, verb, rest @ ..] = args else {
            return None;
        };
        let (source, implementation, suite) = match (verb.as_str(), rest) {
            ("target", [source, flag, out]) if temporary && flag == "-o" => (source, out, None),
            ("test", [emit, source, flag, suite, module, out, ..])
                if emit == "--emit-wasm" && flag == "-o" && module == "--module" =>
            {
                (source, out, Some(File::pin(output, suite)?))
            }
            _ => {
                let mut product = previous?;
                if !temporary
                    || !product.temporary
                    || product.cover.is_some()
                    || !product.compiler.matches(input, compiler)
                {
                    return None;
                }
                match (verb.as_str(), rest) {
                    ("test", [emit, _, flag, suite, ..])
                        if emit == "--emit-wasm" && flag == "-o" && product.suite.is_none() =>
                    {
                        product.suite = Some(File::pin(output, suite)?);
                    }
                    ("cover", [source, flag, copy])
                        if flag == "-o" && product.source.matches(input, source) =>
                    {
                        product.cover = Some(File::pin(output, copy)?);
                    }
                    _ => return None,
                }
                return Some(product);
            }
        };
        if !bundled_tool(input.get(compiler).ok()?, bundled_compiler()) {
            return None;
        }
        Some(Self {
            compiler: File::pin(input, compiler)?,
            source: File::pin(input, source)?,
            implementation: File::pin(output, implementation)?,
            suite,
            cover: None,
            temporary,
            policy_target: verb == "target",
        })
    }

    fn matches(
        &self,
        disk: &Disk,
        temporary: bool,
        suite: &str,
        target: &str,
        request: &[String],
    ) -> bool {
        if self.temporary != temporary
            || !self.implementation.matches(disk, target)
            || self
                .suite
                .as_ref()
                .is_some_and(|file| !file.matches(disk, suite))
        {
            return false;
        }
        match (&self.cover, request) {
            (Some(probes), [copy]) => probes.matches(disk, copy),
            (None, [compiler, op, source, flag, _]) => {
                op == "cover"
                    && flag == "-o"
                    && self.compiler.matches(disk, compiler)
                    && self.source.matches(disk, source)
            }
            _ => false,
        }
    }
}

pub(super) fn minimum(
    previous: Option<Product>,
    disk: &Disk,
    temporary: bool,
    suite: &str,
    target: &str,
    request: &[String],
) -> Result<Option<u8>> {
    let bytes = disk.get(target)?;
    if let Some(product) = previous.filter(|p| p.matches(disk, temporary, suite, target, request)) {
        if product.policy_target {
            return policy::compiled_minimum(bytes);
        }
        // A paired production build has opaque user sections. Its actual
        // coverage requirement is already in the generated suite.
    } else {
        policy::saved_target(bytes)?;
    }
    Ok(None)
}
