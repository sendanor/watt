"""Fresh supplemental coverage. Never consume a saved report as a verdict."""
from collections import Counter
import fcntl
import stat
from hashlib import sha256
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import re
import resource
import mmap
import signal
import secrets
import time

GUARD = "src/host/test_jit_cache.rs"
SHARED = "src/host/cache.rs"
HOST = "src/host.rs"

# 5dac3c3's 70 source paths, sorted with one LF per path. This pins the
# original inventory only. All counters must come from the current run.
BASE_PATHS_SHA256 = "b6a6f1c1f119908aed6bcc11ef317680ac04f0e943256a8a78d01cb7732b1383"
JOB_SOURCES = {
    "src/build_jobs.rs",
    "src/build_jobs/admission.rs",
    "src/build_jobs/admission/observations.rs",
    "src/build_jobs/broker.rs",
    "src/build_jobs/broker/mounts.rs",
    "src/build_jobs/cli.rs",
    "src/build_jobs/client.rs",
    "src/build_jobs/commands.rs",
    "src/build_jobs/compiler_features.rs",
    "src/build_jobs/execute.rs",
    "src/build_jobs/frontend.rs",
    "src/build_jobs/local.rs",
    "src/build_jobs/product.rs",
    "src/build_jobs/reserved.rs",
    "src/build_jobs/rpc.rs",
    "src/build_jobs/server.rs",
    "src/build_jobs/snapshot.rs",
    "src/build_jobs/tools.rs",
    "src/build_jobs/wire.rs",
}

# These modules land together. The three dedicated unit modules are
# mapped by the ordinary unit binary, never exempted from the joint gate.
DURABLE_PRODUCTION = {
    "src/build_jobs/durable_queue.rs",
    "src/build_jobs/durable_queue/worker.rs",
    "src/build_jobs/generation_supervisor.rs",
    "src/build_jobs/generation_supervisor/build.rs",
    "src/build_jobs/journal.rs",
    "src/build_jobs/profile_manifest.rs",
    "src/build_jobs/retained_products.rs",
    "src/build_jobs/server/activation.rs",
}
DURABLE_UNITS = {
    "src/build_jobs/generation_supervisor/tests.rs",
    "src/build_jobs/journal/tests.rs",
    "src/build_jobs/profile_manifest/tests.rs",
}


def require(condition, message):
    if not condition:
        raise ValueError(message)


def digest(path):
    with path.open("rb") as stream:
        result = sha256()
        for block in iter(lambda: stream.read(1024 * 1024), b""):
            result.update(block)
        return result.hexdigest()


# Independently reviewed additions after the pinned 89-path inventory.
# The separate four-mode classifier checks the actual Cargo declarations,
# include-only body and exact source mapping of these optional scopes.
OPERATOR_SOURCES = {"src/native_operator.rs", "src/native_profile_main.rs"}
THREAD_SOURCES = {"src/thread_pair/main.rs", "src/thread_pair/engine.rs"}
PROOF_UNIT = "src/proof/tests.rs"
ORDINARY_ADDITIONS = {"src/compiler/interleave.rs", "src/host/gc_profile.rs", PROOF_UNIT}
OPTIONAL_SOURCES = OPERATOR_SOURCES | THREAD_SOURCES


def ordinary_paths(paths):
    return set(paths) - {GUARD} - OPTIONAL_SOURCES


def inventory(expected, stock, root=Path(".")):
    paths = set(expected)
    durable = DURABLE_PRODUCTION | DURABLE_UNITS
    additions = OPTIONAL_SOURCES | ORDINARY_ADDITIONS | durable
    require(durable <= paths, "incomplete durable build source inventory")
    for name in DURABLE_UNITS:
        module = Path(name).parent
        declaration = f'#[cfg(test)]\n#[path = "{module.name}/tests.rs"]\nmod tests;'
        require(declaration in (root / module.with_suffix(".rs")).read_text(),
                f"review changed unit-only declaration: {name}")
    # Pin the complete module header. A substring could also match a block
    # comment, or be preceded by a cfg or path override.
    proof = (root / "src/proof.rs").read_text()
    header = ("//! Offline proof checking for the bounded, stateless i32 profile.\n"
              "mod kernel;\nmod model;\nmod replay;\nmod report;\nmod search;\n"
              "#[cfg(test)]\nmod tests;\n")
    require(proof.startswith(header)
            and proof.splitlines().count("mod tests;") == 1,
            f"review changed unit-only declaration: {PROOF_UNIT}")
    require(len(expected) == len(paths) == 89 + len(additions)
            and additions <= paths and GUARD in paths,
            "review changed production inventory")
    require(JOB_SOURCES <= paths, "missing build job sources")
    base = "".join(f"{path}\n" for path in sorted(paths - JOB_SOURCES - additions))
    require(sha256(base.encode()).hexdigest() == BASE_PATHS_SHA256, "changed base source paths")
    require(len(stock) == len(set(stock)) and set(stock) == ordinary_paths(paths),
            "ordinary mapped source inventory differs")


def report(text, paths):
    # LLVM may report multiple instantiations per source function. Use its
    # exact source totals, never add counters across binaries or modes.
    require(text.endswith("end_of_record\n"), "truncated coverage")
    records = {}
    for part in text.split("end_of_record\n"):
        if not part:
            continue
        lines = part.splitlines()
        require(lines[0].startswith("SF:"), "missing source record")
        path = str(Path(lines[0][3:]).resolve().relative_to(Path.cwd()))
        require(path in paths and path not in records, f"unexpected source: {path}")
        totals, hits = {}, {}
        functions, counts = Counter(), Counter()
        called = 0
        for row in lines[1:]:
            key, _, value = row.partition(":")
            if key in ("LF", "LH", "FNF", "FNH"):
                require(key not in totals, f"duplicate {key}: {path}")
                totals[key] = int(value)
            if key in ("FN", "FNDA"):
                value, name = value.split(",", 1)
                require(name and int(value) >= 0, f"invalid function: {path}")
                (functions if key == "FN" else counts)[name] += 1
                if key == "FNDA" and int(value) > 0:
                    called += 1
            if key == "DA":
                line, count, *_ = value.split(",")
                require(int(line) not in hits, f"duplicate line: {path}")
                hits[int(line)] = int(count)
        require(totals.keys() == {"LF", "LH", "FNF", "FNH"} and hits,
                f"incomplete totals: {path}")
        # LLVM totals combine instantiations and co-located functions.
        # FN and FNDA still have to pair exactly, including duplicates.
        require(functions and functions == counts and totals["FNH"] <= called and
                0 <= totals["FNH"] <= totals["FNF"] <= sum(functions.values()) and
                0 <= totals["LH"] <= totals["LF"], f"invalid counters: {path}")
        if paths[path]:
            require(totals["LF"] == totals["LH"] > 0 and min(hits.values()) > 0,
                    f"uncovered lines: {path}")
            require(totals["FNF"] == totals["FNH"] > 0, f"uncovered functions: {path}")
            if path in (GUARD, SHARED):
                print(path, totals)
        records[path] = hits
    require(records.keys() == paths.keys(), "missing source coverage")
    return records


def anchors(hits, path, *needles):
    lines = Path(path).read_text().splitlines()
    for needle in needles:
        line, = [i for i, text in enumerate(lines, 1) if needle in text]
        require(hits[path].get(line, 0) > 0, f"missing {path}:{line} {needle}")


def build(stage, work, args):
    # Cargo embeds an absolute CLI path in the environment test. Build all
    # three artifacts together and retain that executable at the original path.
    target = work / "jit-target"
    target.mkdir(mode=0o700)
    command = ["cargo", "test", "--no-run", "--locked", *args, "--features", "test-jit-cache",
               "--bin", "watt", "--test", "environment", "--message-format=json"]
    env = dict(os.environ, WATT_COVERAGE_WRAPPER="1",
               RUSTC_WORKSPACE_WRAPPER=str(Path("scripts/coverage.sh").resolve()),
               CARGO_TARGET_DIR=str(target), LLVM_PROFILE_FILE=str(stage / "build" / "%m-%p.profraw"))
    (stage / "build").mkdir(mode=0o700)
    with (stage / "cargo.jsonl").open("xb") as log:
        subprocess.run(command, env=env, stdout=log, check=True, pass_fds=(9,))
    events = [json.loads(line) for line in (stage / "cargo.jsonl").read_bytes().splitlines()]
    require(events[-1].get("reason") == "build-finished" and events[-1].get("success") is True,
            "missing Cargo completion")
    artifacts = [obj for obj in events if obj["reason"] == "compiler-artifact" and obj.get("executable")]
    expected = {"unit": ("watt", ["bin"], True), "cli": ("watt", ["bin"], False),
                "environment": ("environment", ["test"], True)}
    result = {}
    for name, (crate, kind, is_test) in expected.items():
        obj, = [obj for obj in artifacts if obj["target"]["name"] == crate and
                obj["target"]["kind"] == kind and obj["profile"]["test"] == is_test]
        source = "tests/environment.rs" if name == "environment" else "src/main.rs"
        path = Path(obj["executable"])
        require(obj["features"] == ["test-jit-cache"] and obj["profile"]["debug_assertions"]
                and Path(obj["target"]["src_path"]).resolve() == Path(source).resolve()
                and path.resolve(strict=True) == path and path.is_relative_to(target / "debug"),
                f"unexpected {name} artifact")
        binary = stage / name
        shutil.copy2(path, binary)
        require(digest(binary) == digest(path), "staged object changed")
        result[name] = path
    dep = result["environment"].with_suffix(".d")
    shutil.copyfile(dep, stage / "environment.d")
    with (stage / "environment").open("rb") as stream, mmap.mmap(stream.fileno(), 0, access=mmap.ACCESS_READ) as image:
        require(result["cli"] == target / "debug/watt" and
                f"# env-dep:CARGO_BIN_EXE_watt={result['cli']}" in dep.read_text().splitlines() and
                image.find(os.fsencode(result["cli"])) >= 0, "environment executable has the wrong CLI")
    return result


CONTROL = "host::cache::test_jit_cache::tests::only_a_private_exact_run_configuration_is_accepted"
CASES = ("shared_external_reports_match_native_merges",
         "shell_commits_one_batch_and_propagates_child_status")


def mapped_uid(identity, uid):
    return identity in ([uid, uid, "1"], [uid, "0", "1"])


def mapping_probe():
    # Keep kernel identity checks aligned with namespace_overflow_owner.
    # This runs once before the ordinary gate and again at actual use.
    uid = str(os.getuid())
    single = mapped_uid(Path("/proc/self/uid_map").read_text().split(), uid)
    prefix = [] if single else ["unshare", "--user", "--map-current-user", "--"]
    probe = ('import os; print(os.getuid(), *open("/proc/self/uid_map").read().split(), '
             'open("/proc/sys/kernel/overflowuid").read().strip())')
    result = subprocess.check_output([*prefix, sys.executable, "-I", "-c", probe],
                                     text=True, timeout=10)
    active, *identity, overflow = result.split()
    require(active == uid and mapped_uid(identity, uid) and
            0 < int(overflow) < 2**32 and int(overflow) != os.getuid(),
            "need a single-user mapping and a distinct kernel overflow UID")
    return prefix, " ".join([active, *identity]) + "\n", int(overflow)


def private_path(path):
    info = path.lstat()
    require(path.is_dir() and path.resolve(strict=True) == path and
            info.st_uid == os.getuid() and stat.S_IMODE(info.st_mode) == 0o700,
            "need a canonical, private directory owned by the active user")


def require_scratch_lease(work, descriptor=9):
    path = work / ".watt-test-lock"
    lock = path.lstat()
    require(stat.S_ISREG(lock.st_mode) and lock.st_nlink == 1 and
            lock.st_uid == os.getuid() and stat.S_IMODE(lock.st_mode) == 0o600 and
            os.path.samestat(lock, os.fstat(descriptor)), "scratch ownership descriptor missing")
    # First prove an independent open conflicts. Then prove that the
    # inherited descriptor is the held open description, not another
    # descriptor to the same inode while a foreign owner holds the lease.
    with path.open("rb") as other:
        try:
            fcntl.flock(other, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            pass
        else:
            raise ValueError("scratch is unlocked")
    try:
        fcntl.flock(descriptor, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except BlockingIOError as error:
        raise ValueError("inherited descriptor does not hold the scratch lease") from error
    # Do not unlock: descendants must inherit the same held description.


def preflight(work, receipt):
    require(sys.platform == "linux" and __debug__, "use Linux with Python assertions enabled")
    private_path(work)
    private_path(receipt)
    require(not any(os.statvfs(path).f_flag & os.ST_NOEXEC for path in (work, receipt)),
            "scratch and staged evidence must permit execution")
    require(not work.is_relative_to(receipt) and not receipt.is_relative_to(work),
            "keep evidence outside scratch")
    require(os.sched_getaffinity(0) and all(shutil.which(name) for name in
            ("strace", "flock", "rustc", "llvm-cov", "llvm-profdata")), "missing host tools or CPU")
    # Match the producer's LLVM version, not merely command availability.
    rust = subprocess.check_output(["rustc", "-vV"], text=True, timeout=10)
    version = re.search(r"^LLVM version:\s*(\d+\.\d+\.\d+)", rust, re.MULTILINE)
    require(version is not None, "missing Rust LLVM identity")
    for tool in ("llvm-cov", "llvm-profdata"):
        text = subprocess.check_output([tool, "--version"], text=True, timeout=10)
        actual = re.search(r"LLVM version:?\s*(\d+\.\d+\.\d+)", text)
        require(actual is not None and actual[1] == version[1], f"incompatible LLVM tool: {tool}")
    require_scratch_lease(work)
    prefix, _, overflow = mapping_probe()
    anchor = None
    if not prefix:
        anchor = Path(os.environ["HOME"])
        private_path(anchor)
        require(anchor in work.parents, "mapped scratch must be below private HOME")
    for parent in work.parents:
        info = parent.stat()
        require((info.st_uid in (0, os.getuid()) or
                 (anchor and parent in anchor.parents and info.st_uid == overflow))
                and (info.st_mode & 0o022 == 0 or info.st_mode & stat.S_ISVTX),
                "untrusted scratch ancestor")
    require(not any(k in os.environ for k in ("WATT_TEST_JIT_CACHE_DIR",
            "WATT_TEST_JIT_CACHE_TOKEN", "WATT_TEST_CACHE_DIR", "WATT_BUILD_CACHE_DIR",
            "LLVM_PROFILE_FILE")), "fresh coverage requires unset caches and profile destination")
    # Exercise the actual tracer options on a child with no project input.
    subprocess.run(["strace", "-f", "-yy", "-s", "0", "--kill-on-exit",
                    "-e", "trace=openat,openat2,read,pread64,rename,renameat,renameat2",
                    "-o", os.devnull, "--", sys.executable, "-I", "-c", "pass"],
                   check=True, timeout=10, pass_fds=(9,))
    resource_guard(work, receipt)


def resource_guard(*paths):
    available = next(int(line.split()[1]) for line in Path("/proc/meminfo").read_text().splitlines()
                     if line.startswith("MemAvailable:"))
    psi = Path("/proc/pressure/memory").read_text()
    pressure = float(re.search(r"some avg10=([0-9.]+)", psi)[1])
    require(available >= 2300 * 1024 and pressure <= 5 and
            all(shutil.disk_usage(path).free >= 12 * 1024**3 for path in paths),
            "private JIT gate needs 2300 MiB RAM, memory PSI <=5% and 12 GiB free disk")


def namespace_tests(stage, work, env):
    # Exercise both sides of the temporary-directory boundary under a real
    # single-UID mapping. No privilege, mount or change on the parent host.
    home = work / "mapped-home"
    home.mkdir(mode=0o700)
    prefix, mapping, _ = mapping_probe()
    (stage / "uid-map.txt").write_text(mapping)
    for label, tmp in (("outside", work), ("inside", home)):
        raw = stage / f"unit-{label}.profraw"
        with (stage / f"unit-{label}.log").open("xb") as log:
            subprocess.run([*prefix, stage / "unit", "--exact", CONTROL],
                           env=dict(env, HOME=str(home), TMPDIR=str(tmp), LLVM_PROFILE_FILE=str(raw)),
                           stdout=log, pass_fds=(9,), check=True)
        text = (stage / f"unit-{label}.log").read_text()
        require(f"test {CONTROL} ... ok" in text and "test result: ok. 1 passed;" in text,
                "missing user namespace control")


def pair_inventory(stage, suite_pid):
    groups, children = {}, set()
    suite = None
    for path in stage.glob("pair-*.profraw"):
        match = re.fullmatch(r"pair-(\d+_\d+)-(\d+)\.profraw", path.name)
        require(match and path.is_file() and not path.is_symlink() and path.stat().st_size,
                "invalid environment profile")
        module, pid = match.groups()
        require(pid not in children, "duplicate environment process")
        if pid == str(suite_pid):
            suite = module
        children.add(pid)
        groups[module] = groups.get(module, 0) + 1
    require(sorted(groups.values()) == [1, 107], "expected 107 fresh CLI children and one libtest")
    require(groups.get(suite) == 1, "wrong libtest profile identity")
    return groups


def pair_export(stage, groups):
    for module, count in groups.items():
        name, source = ("cli", "src/main.rs") if count == 107 else ("environment", "tests/environment.rs")
        profile = stage / f"pair-{name}.profdata"
        raw = sorted(stage.glob(f"pair-{module}-*.profraw"))
        require(len(raw) == count, "pair inputs changed")
        subprocess.run(["llvm-profdata", "merge", "-failure-mode=any", "-sparse", *raw, "-o", profile], check=True)
        data = subprocess.run(["llvm-cov", "export", "-format=lcov", stage / name,
                               f"-instr-profile={profile}", source], capture_output=True, check=True)
        require(not data.stderr, data.stderr.decode())
        (stage / f"pair-{name}.lcov").write_bytes(data.stdout)
        text = data.stdout.decode()
        report(text, {source: False})
        # Use the measured function definition, not an address or mangled name.
        lines = Path(source).read_text().splitlines()
        for case in (("main",) if name == "cli" else CASES):
            number, = [i for i, line in enumerate(lines, 1) if line.startswith(f"fn {case}(")]
            symbol, = [row.split(",", 1)[1] for row in text.splitlines()
                       if row.startswith(f"FN:{number},")]
            require(f"FNDA:{count},{symbol}" in text.splitlines(), f"wrong invocation count for {case}")


def run_pair(binary, stage, settings):
    # A Python signal handler that raises inside Popen can lose the new
    # process before it is assigned. Latch cancellation from before spawn
    # through wait, then tear down the new session from the owning thread.
    pending = None

    def cancel(signum, _frame):
        nonlocal pending
        if pending is None:
            pending = signum

    def check_cancelled():
        if pending is not None:
            raise SystemExit(128 + pending)

    deadline = time.monotonic() + 90
    previous = {}
    try:
        for sig in (signal.SIGTERM, signal.SIGHUP, signal.SIGINT):
            previous[sig] = signal.signal(sig, cancel)
        with (stage / "pair.log").open("xb") as log:
            check_cancelled()
            proc = subprocess.Popen([binary, "--exact", *CASES, "--test-threads=1", "--show-output"],
                                    stdout=log, env=settings, start_new_session=True, pass_fds=(9,))
            try:
                while True:
                    check_cancelled()
                    resource_guard(Path.cwd(), stage)
                    require(time.monotonic() < deadline, "environment deadline")
                    try:
                        code = proc.wait(timeout=.1)
                        break
                    except subprocess.TimeoutExpired:
                        continue
            finally:
                # The unreaped session leader keeps this group ID reserved.
                # Never target a PID after a successful wait.
                if proc.returncode is None:
                    try:
                        os.killpg(proc.pid, signal.SIGKILL)
                    except ProcessLookupError:
                        pass
                    proc.wait()
    finally:
        for sig, handler in previous.items():
            signal.signal(sig, handler)
    check_cancelled()
    (stage / "pair.status").write_text(f"{code}\n")
    require(code == 0 and time.monotonic() < deadline, "environment failure or deadline")
    return proc.pid


def environment_pair(stage, work, paths, env):
    # One libtest process keeps OnceLock. Its only grant-free selectors get
    # an independent empty JIT cache. Every project and disk stays fresh.
    case = work / "environment-pair"
    cache = case / "cache"
    modules = cache / "modules"
    for folder in (case, cache, modules):
        folder.mkdir(mode=0o700)
    token = secrets.token_hex(32)
    for name, text in (("owner", f"watt-test-jit-v1\n{token}\n"),
                       ("config.toml", f"[cache]\ndirectory = {json.dumps(str(modules), ensure_ascii=False)}\n")):
        with (cache / name).open("x") as stream:
            stream.write(text)
    opts = dict(env, WATT_TEST_JIT_CACHE_DIR=str(cache), WATT_TEST_JIT_CACHE_TOKEN=token,
                TMPDIR=str(case), WATT_TEST_SCRATCH=str(case),
                LLVM_PROFILE_FILE=str(stage / "pair-%m-%p.profraw"))
    before = resource.getrusage(resource.RUSAGE_CHILDREN)
    start = time.monotonic_ns()
    suite_pid = run_pair(paths['environment'], stage, opts)
    after = resource.getrusage(resource.RUSAGE_CHILDREN)
    elapsed = time.monotonic_ns() - start
    text = (stage / "pair.log").read_text()
    require("test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured;" in text and
            all(text.count(f"test {case} ... ok") == 1 for case in CASES),
            "missing environment result")
    # Keep these fresh counters separate from the strict-control sample.
    groups = pair_inventory(stage, suite_pid)
    pair_export(stage, groups)
    entries = [p for p in modules.rglob("*") if re.fullmatch(r"[A-Za-z0-9_-]{43}", p.name)]
    require(entries and all(p.is_file() and not p.is_symlink() and p.stat().st_size for p in entries),
            "empty or invalid private module cache")
    (stage / "pair.json").write_text(json.dumps({"cases": CASES, "elapsed_ns": elapsed,
          "cpu_seconds": after.ru_utime + after.ru_stime - before.ru_utime - before.ru_stime,
          "profiles": groups, "suite_pid": suite_pid, "cache_entries": len(entries)}, sort_keys=True))


def export(stage, name, paths):
    raw = sorted(stage.glob(f"{name}-*.profraw"))
    # Five bootstrap builds, three strict comparisons, the warm trace,
    # one changed module and six rejection controls. The unit runs last.
    wanted = ({f"cli-{i}.profraw" for i in range(1, 17)} if name == "cli"
              else {"unit-off.profraw", "unit-17.profraw", "unit-outside.profraw", "unit-inside.profraw"})
    require({p.name for p in raw} == wanted and all(
        p.is_file() and not p.is_symlink() and p.stat().st_size for p in raw
    ), f"incomplete {name} counters")
    profile = stage / f"{name}.profdata"
    subprocess.run(["llvm-profdata", "merge", "-failure-mode=any", "-sparse", *raw, "-o", profile], check=True)
    data = subprocess.run(["llvm-cov", "export", "-format=lcov", stage / name,
                           f"-instr-profile={profile}", *paths], capture_output=True, check=True)
    require(not data.stderr, data.stderr.decode())
    (stage / f"{name}.lcov").write_bytes(data.stdout)
    return report(data.stdout.decode(), paths)


def identity(receipt):
    def git(*args):
        return subprocess.check_output(["git", *args]).decode().strip()

    commit, tree = git("rev-parse", "HEAD"), git("rev-parse", "HEAD^{tree}")
    require((receipt / "identity.txt").read_text().splitlines()[:3] ==
            [f"commit={commit}", f"tree={tree}", f"lock_sha256={digest(Path('Cargo.lock'))}"]
            and not git("status", "--porcelain", "--untracked-files=all")
            and all(line.startswith("H ") for line in git("ls-files", "-v").splitlines()),
            "expected the same clean committed sources")
    subprocess.run(["sha256sum", "--quiet", "-c", receipt / "source.sha256"], check=True)
    return {f.name: digest(f) for f in (receipt / "identity.txt", receipt / "source.sha256",
            receipt / "watt.instrumented", receipt / "unit.instrumented", receipt / "rust.lcov",
            Path("target/debug/watt"))}


def main(work, receipt, args):
    os.umask(0o077)
    require(sys.platform == "linux" and __debug__, "use Linux with Python assertions enabled")
    stock = (work / "measured").read_text().splitlines()
    inventory((work / "expected").read_text().splitlines(), stock)
    require(set((work / "expected").read_text().splitlines()) == set(subprocess.check_output(
        ["git", "ls-files", "src/*.rs"], text=True).splitlines()), "untracked Rust sources")
    before = identity(receipt)
    require(before["rust.lcov"] == digest(Path("target/coverage/rust.lcov")), "stock LCOV changed")
    stock_hits = report((receipt / "rust.lcov").read_text(), dict.fromkeys(stock, True))
    anchors(stock_hits, HOST, "cache::image_engine(")
    stage = receipt / "jit"
    stage.mkdir(mode=0o700)  # No input directory, old counters or accepted stamp.
    # Recheck the live host and the inherited lease after the ordinary gate;
    # no feature compilation begins on stale admission evidence.
    preflight(work, receipt)
    print("Coverage phase: jit-compile", time.monotonic_ns(), file=sys.stderr)
    paths = build(stage, work, args)
    print("Coverage phase: jit-exercise", time.monotonic_ns(), file=sys.stderr)
    unit, cli = stage / "unit", stage / "cli"
    objects = {name: digest(stage / name) for name in paths}
    require(len(set(objects.values())) == 3 and set(objects.values()).isdisjoint(before.values()),
            "feature objects must be distinct from production")
    (stage / "inputs.json").write_text(json.dumps([before, objects], sort_keys=True))
    env = {k: v for k, v in os.environ.items() if not k.startswith("WATT_")}
    # The mapped-UID test needs an outside-home comparison path. It creates
    # its actual fixture beneath the verified private home in this namespace.
    env["TMPDIR"] = str(work)
    require(not list(stage.glob("*.profraw")), "unexpected prior counters")
    tests = subprocess.check_output([unit, "host::cache::", "--test-threads=1"],
                                    env=dict(env, LLVM_PROFILE_FILE=str(stage / "unit-off.profraw")),
                                    pass_fds=(9,))
    (stage / "tests.log").write_bytes(tests)
    checks = ("test_jit_cache::tests::only_a_single_root_or_identity_uid_mapping_allows_unmapped_ancestors",
              "test_jit_cache::tests::only_a_private_exact_run_configuration_is_accepted",
              "tests::image_engine_slots_respect_the_grant_before_and_after_reuse")
    require(b"test result: ok. 6 passed;" in tests
            and all(f"test host::cache::{test} ... ok".encode() in tests for test in checks)
            and (stage / "unit-off.profraw").is_file(),
            "missing cache unit tests")
    with (stage / "controls.log").open("xb") as log:
        subprocess.run([sys.executable, "-I", "scripts/test-jit-cache-experiment.py", work,
                        "target/debug/watt", cli, "--coverage", stage, unit],
                       stdout=log, pass_fds=(9,), check=True)
    namespace_tests(stage, work, env)
    environment_pair(stage, work, paths, env)
    require(len(list(stage.glob("*.profraw"))) == 128, "unexpected profile inventory")
    require(identity(receipt) == before and all(digest(stage / n) == h == digest(paths[n]) for n, h in objects.items()),
            "source or staged object changed")
    full = export(stage, "unit", {GUARD: True, SHARED: True})
    controls = export(stage, "cli", {GUARD: False, SHARED: False, HOST: False})
    for records in (full, controls):
        anchors(records, SHARED, "if std::env::var_os(", "|| std::env::var_os(",
                "let (slot, opt) = if bundled",
                "test_jit_cache::configure", "configure(&mut config)?")
        anchors(records, GUARD, "wasmtime::Cache::from_file(", "config.cache(Some(cache))")
    anchors(full, SHARED, "(&IMAGE_BUNDLED,", "(&IMAGE_COMMAND,")
    anchors(controls, HOST, "cache::image_engine(")
    with (stage / "SHA256SUMS").open("x") as manifest:
        for path in sorted(stage.rglob("*")):
            if path.is_file() and path.name != "SHA256SUMS":
                print(digest(path), " " + str(path.relative_to(stage)), file=manifest)
    with (work / "jit.measured").open("x") as measured:
        print(next(path for path in full if path == GUARD), file=measured)


if __name__ == "__main__":
    if sys.argv[1:2] == ["--preflight"]:
        _, _, work, receipt = sys.argv
        preflight(Path(work), Path(receipt))
    else:
        main(Path(sys.argv[1]), Path(sys.argv[2]), sys.argv[3:])
