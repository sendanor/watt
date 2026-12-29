//! Help is resolved before opening the workspace or starting any host.
use anyhow::{bail, Result};

const OVERVIEW: &str = "WATT  ·  Build and test WebAssembly Text

Usage
  watt COMMAND [OPTIONS]
  watt help COMMAND

Start in the repository
  watt run examples/hello.wat       Print 42
  watt test examples/square/square.watt

Build and run
  check     Check source or Wasm
  build     Compile a production module
  run       Run a function, WASI command or virtual shell
  test      Run or export tests and measure line coverage

Read and edit
  doc       Generate documentation or list tasks
  lint      Find source issues
  fmt       Preview, check or save formatting
  query     Inspect symbols and source
  review    Inspect tests, contracts and workloads
  patch     Preview or save a revision-checked edit
  tool      Run a Wasm editing tool
  expand    Expand macros and pipelines
  repl      Evaluate expressions from stdin
  lsp       Start the language server on stdio

Verify and measure
  prove     Produce a proof certificate
  verify    Check a claim and its evidence
  bench     Measure or compare workloads
  profile   Record CPU samples, instructions and memory growth

Workspace and AI
  library   Find, read and copy bundled sources offline
  disk      Manage a virtual workspace (start with watt disk create)
  explain   Ask the MCP server about code without validating it
  index     Index selected local sources
  generate  Preview a new implementation
  optimize  Compare a proposed optimization

Use watt COMMAND --help for examples or watt --version for the version.
Exit 0 means success, 1 a failed check, 2 a usage or runtime error.
WASI commands return their own exit status.";

// Path, purpose, arguments, defaults and example arguments. Keep help for
// all entry points in one place, including the disk subcommands.
type Topic = (
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    &'static str,
);
#[rustfmt::skip]
const TOPICS: &[Topic] = &[
    ("library","Use the public WATT source library offline.", "orgs | projects [ORG] | list [FILTER] | search TEXT | show PATH | export | install PATH [--disk DISK]",
        "Install ORG/PROJECT, a directory tree or one file here or on a virtual disk. Existing files are never replaced. Export prints the Studio JSON catalog.", "install watt/examples/link"),
    ("check", "Validate source or a Wasm module.", "SOURCE [--root DIR]",
        "Imports resolve within the current directory by default. Success is silent.", "examples/hello.wat"),
    ("build", "Compile without including test cases.", "SOURCE -o MODULE.wasm [--root DIR]\n       [--no-cache | --verify-cache]\n       [--interleave=off|auto|WIDTH]\n       [--strip-custom | --require-verified --certificate FILE [--claims SPEC]]",
        "Choose an output path. An existing output is replaced.\nSet WATT_BUILD_CACHE_DIR to an existing private directory for typed builds.\n--no-cache rebuilds without the cache. --verify-cache rebuilds and compares.\nSet WATT_COMPILER_FUEL on the host for typed builds.\nWATT_TEST_CASES sets the suite budget (default 1024).\nBuilds preserve order by default. Try --interleave=auto for eligible SIMD code.\nUse --interleave=off or 1 to preserve order, or choose a width from 2 to 255.\nVerified builds preserve order and reject auto and widths above 1.\n--strip-custom removes all custom sections, including branch hints, after validation.\nVerified builds require evidence for the final Wasm and cannot strip sections.\nProof options include --report FILE, --compare FILE and --json.", "examples/hello.wat -o target/hello.wasm"),
    ("run", "Run a function or grant a WASI command explicit capabilities.",
        "MODULE [--invoke NAME] [--root DIR | --disk DISK]\n       [--wasm-profile deterministic|relaxed-simd|exceptions|memory64|gc]\n  watt run --wasi [--root DIR | --disk DISK] [--allow-ai PROVIDER]\n           COMMAND.wasm [-- ARGS...]\n  watt run --shell --disk DISK [--allow-git] [--allow-ai PROVIDER --ai-command CHILD.wasm|explain|generate|optimize] [--ai-requests N]\n           SHELL.wasm [-- ARGS...]",
        "Default entry is main. Disk modules must be .wasm files.\nThe deterministic profile is the default. This command rejects all other\nprofiles. Relaxed SIMD, exceptions, Memory64 and GC require separate\noperator authorization through watt-native-profile. GC runs a closed\nmodule or local source with a () -> i32 entry point.\nWASI uses _start. Only --root or --disk mounts /home.\nWATT_COMMAND_FUEL limits direct WASI commands. WATT_COMPILER_FUEL\noverrides it for the compiler launched inside WATTLE.\nWATT_SHELL_LAUNCHES limits child launches per shell (default 32).\nAI is off by default. Choose echo (offline), openai or codex.\nFor a preview use --ai-command generate or optimize.\nFor shell explanations use --ai-command explain.\n--allow-git enables local Git commands on a directory-backed worktree.\nFor architecture review use --allow-ai mcp --ai-command architecture. With --allow-ai mcp,\nset WATT_MCP_PORT and WATT_MCP_TOKEN for the same disk.\nOne request per run by default. Allow up to 32 draft attempts with --ai-requests N. AI cannot be combined with --root.\nUse -- to pass options to a guest. Type help in the virtual shell.", "examples/hello.wat"),
    ("test", "Run inline or external tests, or export a reusable suite.",
        "SOURCE [--suite FILE] [--coverage] [--target MODULE] [--no-cache | --verify-cache]\n  watt test TESTS.watt --impl MODULE\n  watt test --emit-wasm SOURCE -o SUITE.wasm\n  watt test SUITE.wasm --target MODULE [--no-cache | --verify-cache]\n  watt test --disk DISK SUITE.wasm --target MODULE",
        "WATT_TEST_CASES sets the suite budget (default 1024).\nSet WATT_BUILD_CACHE_DIR to reuse artifacts for typed inline tests.\nSet WATT_TEST_CACHE_DIR for eligible compiled suite and target runs.\nRuns inline cases by default. Use --report FILE for JSON results,\n--compare OLD for changes and --root DIR for source imports.", "examples/square/square.watt --coverage"),
    ("doc", "Read documentation and source tasks.", "SOURCE [--json | --format markdown|json|tasks] [--external FILE] [--strict] [--source-only]",
        "Markdown is the default. Repeated format options must select the same format. --strict fails on warnings. Use --format tasks --source-only to list tasks without linking.", "examples/source/docs.watt --format tasks"),
    ("lint", "Check source and report diagnostics.", "--duplicates FILE FILE... --json\n  watt lint --batch [LINT OPTIONS] -- SOURCE...\n  watt lint SOURCE [--style | --simd-hints] [--json] [--strict] [--external FILE] [--source-only]",
        "Warnings are informational unless --strict is set. --style runs the WATT checker for documentation and inline tests on one source. Add --source-only to --style to skip linking. Native lint suggests possible SIMD interleaving by default. --simd-hints adds other SIMD suggestions. Neither affects the strict verdict.\nUse --batch with paths after -- to keep checking after failures.\nEach JSON report occupies one line. The highest file exit status wins.\nSet WATT_LINT_DIAGNOSTICS on the host to change the default of 100.", "examples/source/docs.watt --strict"),
    ("fmt", "Format a source file.", "SOURCE [--check | --write | --parameter-hints]",
        "Print a preview by default. --check exits 1 if formatting would change.\nOnly --write saves the result. --parameter-hints adds parameter comments to the preview.", "examples/bytes.watt --check"),
    ("query", "Inspect a source tree.", "SOURCE [--stdin] [--symbol NAME] [--type NAME] [--select QUERY] [--format json|source] [--parameter-hints]",
        "The default JSON result includes a revision for checked edits. --type reports an entry record layout and source spans. Use --stdin to inspect up to 4 MiB of unsaved text. --parameter-hints adds verified argument labels to the JSON report.", "examples/source/docs.watt --symbol double"),
    ("review", "Inspect the implementation and its acceptance rules.", "SOURCE\n              --architecture FILE FILE... --json [--approve REVISION] [--mcp-port PORT]",
        "Print JSON without running tests or writing files. Architecture review previews selected MCP disk paths. Approve the revision to send them to the displayed model.", "examples/measure/square.watt"),
    ("patch", "Preview a checked patch.", "SOURCE PATCH.json [--write] [--json]",
        "Use query for the current revision. Only --write saves the edit.", "target/main.wat target/edit.json --json"),
    ("tool", "Preview an edit from a Wasm tool.", "PROGRAM.wasm SOURCE [--disk DISK] [--write] [--json]",
        "Both inputs are local unless --disk is set. Only --write saves.", "target/edit.wasm examples/source/main.wat"),
    ("expand", "Print expanded source.", "SOURCE [--unfused] [--json]",
        "Pipelines are fused by default. --json includes mapping information.", "examples/source/pipeline.watt"),
    ("repl", "Evaluate one expression per line from stdin.", "",
        "The default type is i32. Enter :quit or send EOF to finish.", ""),
    ("lsp", "Serve editor requests over stdio.", "",
        "Start in the workspace root. Stdout carries only protocol messages.", ""),
    ("prove", "Search for evidence and save a certificate.", "SOURCE|MODULE [--claims SPEC] [--scope ir|wasm] -o CERTIFICATE",
        "Use --json, --report FILE or --compare OLD to inspect claims.\nMissing evidence leaves a claim open.", "examples/proof/inline.watt -o target/inline.cert"),
    ("verify", "Check evidence against source or Wasm.", "SOURCE|MODULE [--claims SPEC] [--certificate FILE]\n              [--scope ir|wasm] [--json] [--report FILE] [--compare OLD]",
        "Source evidence alone cannot verify the final Wasm.", "examples/proof/inline.watt --certificate target/inline.cert"),
    ("bench", "Run a benchmark or recheck a saved measurement.",
        "SOURCE [--suite FILE] [--iterations N] [--samples N] [--seed N]\n  watt bench SOURCE --emit-wasm -o HARNESS.wasm\n  watt bench SUITE --target MODULE [--max-ns N] [--baseline REPORT]\n             [--baseline-target MODULE]\n  watt bench --recheck REPORT --max-ns N",
        "WATT_TEST_CASES sets the suite budget (default 1024).\nRuns inline cases by default. Use --json, --report FILE or --root DIR.", "examples/measure/square.watt --json"),
    ("profile", "Profile a numeric export in a closed module.",
        "SOURCE|MODULE.wasm [--invoke NAME] [--arg VALUE]... [--iterations N]\n               [--pprof FILE] [--no-sampling] [--report FILE] [--json] [--root DIR]",
        "Runs main once by default. Supply --arg in parameter order, one WAT number or parenthesized v128.const per argument. --no-sampling keeps instruction counters.", "examples/measure/profile.watt --pprof target/profile.pb"),
    ("disk", "Manage an image or a directory-backed workspace.", "COMMAND [ARGS...]",
        "create     Initialize a new disk\nmigrate    Copy into a fresh indexed image\nlist       Show paths under /home\ncat        Read a file as bytes\nput        Preview or save a file\nsnapshot   Read source and the disk revision as JSON\n\nHost quotas: WATT_DISK_FILES, WATT_DISK_DIRECTORIES,\nWATT_DISK_FILE_BYTES and WATT_DISK_BYTES.\nUse watt disk COMMAND --help for details.", "list my-disk"),
    ("disk migrate", "Copy a disk into a new indexed image.", "SOURCE DEST",
        "Keep the original disk unchanged. Also compacts an indexed image.", "my-disk next.wdisk"),
    ("disk create", "Initialize a new disk.", "[--dir | --indexed] DISK [HOST_FILE...]",
        "The default is a portable image. --indexed enables range reads.\n--dir stores ordinary files under DISK/files/.\nFiles are imported by basename. Choose a new disk path.", "--dir my-disk examples/hello.wat"),
    ("disk list", "List guest paths in name order.", "DISK [--json]",
        "Default output is one /home path per line. --json returns a string array.", "my-disk --json"),
    ("disk cat", "Write the exact guest file bytes to stdout.", "DISK GUEST_PATH",
        "Use a path from watt disk list. No newline is added.", "my-disk /home/hello.wat"),
    ("disk put", "Copy one host file to the disk.", "DISK GUEST_PATH HOST_FILE [--revision SHA256] [--dry-run]",
        "By default this creates or replaces the file. --dry-run checks the copy\nwithout publishing it. Use --revision to reject an outdated disk.", "my-disk /home/hello.wat examples/hello.wat --dry-run"),
    ("disk snapshot", "Read the disk revision and UTF-8 source files.", "DISK [--paths | --select SOURCE... | --project SOURCE... | --preview SOURCE HOST_FILE]",
        "JSON includes revision and sorted [path, text] pairs for WAT and WATT.\n--paths lists names only. --select reads named sources. --project follows imports.\n--preview reads the old entry and follows imports from the host draft.", "my-disk"),
    ("explain", "Ask the configured MCP server to explain raw code.",
        "DISK_PATH [--lines N-M] [--question TEXT]\n               [--mcp-port PORT] [--json]",
        "Uses WATT_MCP_PORT and WATT_MCP_TOKEN on loopback. The server needs\n--allow-ai. Use a relative disk path. Lines are inclusive, starting at 1.\nDefault is the entire file. No validation, compilation or writes.", "src/main.watt --lines 2-5 --question \"How does this work?\""),
    ("index", "Index explicitly selected local files.", "FILE... [--root DIR] [--json]",
        "The current directory is the default workspace. No model is called.", "examples/agent/math.watt --json"),
    ("generate", "Preview an implementation against independent checks.",
        "TASK --output FILE --suite CHECKS [--use LIB] [--claims SPEC]\n                (--provider codex | --provider openai | --mock FILE)\n                [--model MODEL] [--root DIR] [--write] [--json]",
        "Only --write publishes. Live providers receive selected inputs.\nCodex uses a ChatGPT login. OpenAI uses --model or WATT_MODEL.\n--openai MODEL and --provider mock --mock FILE also work.\nSet --iterations N and --tokens N to limit the session.", "\"Reuse add\" --root examples/agent --use math.watt \\\n    --suite checks.watt --output answer.watt --mock reuse.json"),
    ("optimize", "Check a candidate against tests and a benchmark.",
        "FILE --suite CHECKS --benchmark SUITE [--claims SPEC]\n                (--provider codex | --provider openai | --mock FILE)\n                [--model MODEL] [--root DIR] [--write] [--json]\n  watt optimize --target cpu --baseline REPORT --mock-candidates FILE",
        "Preview by default. Live providers receive selected inputs.\nCodex uses a ChatGPT login. OpenAI uses --model or WATT_MODEL.\n--openai MODEL and --provider mock --mock FILE also work.\nRecheck correctness before accepting a speedup.", "--target cpu --baseline examples/agent/baseline.json \\\n    --mock-candidates examples/agent/candidates.json"),
];

fn topic(name: &str) -> Option<&'static Topic> {
    TOPICS.iter().find(|t| t.0 == name)
}

// Suggest a single insertion, deletion, replacement or adjacent transposition.
// A typo must never dispatch a potentially destructive command.
fn similar(a: &str, b: &str) -> bool {
    let (a, b) = if a.len() >= b.len() { (a, b) } else { (b, a) };
    if !a.is_ascii() || !b.is_ascii() || a.len() - b.len() > 1 {
        return false;
    }
    let i = a.bytes().zip(b.bytes()).take_while(|(x, y)| x == y).count();
    if a.len() != b.len() {
        return a.get(i + 1..) == b.get(i..);
    }
    a.get(i + 1..) == b.get(i + 1..)
        || (i + 1 < a.len()
            && a.as_bytes()[i] == b.as_bytes()[i + 1]
            && a.as_bytes()[i + 1] == b.as_bytes()[i]
            && a[i + 2..] == b[i + 2..])
}

fn overview() {
    println!("{OVERVIEW}");
    #[cfg(target_os = "linux")]
    println!("For local build jobs, start with watt build submit --help.");
}

pub(crate) fn usage((name, description, usage, notes, example): &Topic) -> String {
    format!("{description}\n\nUsage\n  watt {name} {usage}\n\n{notes}\n\nExample\n  watt {name} {example}\n")
}

#[cfg(target_os = "linux")]
pub(crate) fn build_usage() -> String {
    usage(topic("build").expect("build is a native command"))
}

pub fn show(args: &[String]) -> Result<bool> {
    let Some(command) = args.first() else {
        overview();
        return Ok(true);
    };
    if matches!(command.as_str(), "--version" | "-V") {
        println!("watt {}", env!("CARGO_PKG_VERSION"));
        return Ok(true);
    }
    let explicit = matches!(command.as_str(), "help" | "--help" | "-h");
    let words = &args[usize::from(explicit)..];
    let Some(name) = words.first() else {
        overview();
        return Ok(true);
    };
    let help = explicit
        || words
            .iter()
            .take_while(|s| *s != "--")
            .any(|s| s == "-h" || s == "--help");
    let mut path = name.clone();
    if name == "disk" {
        if let Some(sub) = words.get(1).filter(|s| !s.starts_with('-')) {
            path = format!("disk {sub}");
        }
    }
    let Some(details) = topic(&path) else {
        let expected = if name == "disk" {
            "expected disk create, migrate, list, cat, put or snapshot"
        } else {
            "unknown command"
        };
        if let Some(t) = TOPICS.iter().find(|t| similar(&path, t.0)) {
            bail!(
                "{expected} {path:?}. Did you mean 'watt {}'? See 'watt {} --help'.",
                t.0,
                t.0
            );
        }
        bail!("{expected} {path:?}. Run 'watt --help' to list commands.");
    };
    if help {
        print!("{}", usage(details));
    }
    Ok(help)
}

pub fn known(name: &str) -> bool {
    topic(name).is_some()
}
