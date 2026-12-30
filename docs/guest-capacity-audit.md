# Guest memory and capacity audit

[WATT-070](../CHANGELOG.md) · Source snapshot `390fb86` · WATT bootstrap guests, including the WATTLE shell

A larger host memory grant alone cannot fit a larger source in the compiler. The compiler reserves adjacent regions at fixed addresses. At `390fb86`, only its case table and report could allocate more pages. See the [later measurements](#compiler-additions-after-the-original-inventory) for branch hints and exception tags. Among the other six guests, only the source tool grows memory, and only for an explanation request. A program compiled by these tools has its own memory declaration and its own host checks.

This is a source and Git history review. The test links identify assertions in the repository. The original inventory is static. The dated supplement records separate checks. The [bootstrap profile](../bootstrap/README.md), [type rules](../bootstrap/types.md) and [host settings](../bootstrap/mvp2.md) describe separate contracts. This review covers the guest side. The native CLI and WATT Studio deployment grants require their own evidence.

## How to read the ledger

Each row names the source owner and the quantity it protects. KiB and MiB use powers of two. Byte addresses start at zero and end addresses are exclusive. Argument counts include the program name and the byte budget includes string terminators. A parser, caller, encoding, earlier allocation or host may impose a tighter bound than an individual check.

Git records **`nor-agent` as author for every origin below**. The first revision in a row dates the relevant facility or guard. Later revisions identify material changes or the more specific guard described there. Inspect the patch with `git show REV -- bootstrap/FILE.watt` and follow the expression with `git log --reverse -G 'EXPRESSION' 390fb86 -- bootstrap/FILE.watt`. The revision locators use this repository's history. They establish when the code appeared and the recorded author. They do not identify a human decision maker. Unless a comment, arithmetic dependency or contract is cited, the reason for choosing the particular number and any workload used to set it are **unknown**. In particular, a region fitting its neighbors explains why an unchecked increase is unsafe. It supplies no evidence that the region is large enough in practice.

### Instance floors

One WebAssembly page holds 65,536 bytes. These declarations have no explicit memory maximum. The loader must admit the initial pages before any guest check runs. A large minimum also does not tell us how much resident memory the guest touches.

| Guest and declaration | Initial pages | Purpose and origin |
| --- | ---: | --- |
| [Compiler](../bootstrap/compiler.watt#L15) | 210 | `93c9291` started with 192. `55ccc7a` added a padding page and 16 pages for original source. `552efe2` added one semantic page. The [GC arena](../bootstrap/compiler.watt#L1610) grows by six pages on first allocation. |
| [Shell](../bootstrap/shell.watt#L12) and [file tools](../bootstrap/tools.watt#L13) | 1 each | `e626e1a` keeps argument vectors, scratch and I/O buffers in a single page per instance. |
| [Library reader](../bootstrap/library.watt#L12) | 66 | `f4a33dd` reserves a catalog window, command scratch and lookahead. |
| [Source tools](../bootstrap/source.watt#L12) | 256 | `dfc3a72` allocated 130 pages for formatting. `828c69c` extended the layout to 180 for symbols and signatures. `ce3e7d6` added list ends and JSON output. |
| [Editor](../bootstrap/editor.watt#L5) | 131 | `1b2e535` stages field traffic and two 4 MiB regions. LSP operations reuse storage. |
| [Measurement driver](../bootstrap/measure.watt#L33) | 62 | `3590e30` fits the benchmark input array, sample storage and scratch. The workload table has one slot with maximum one. |

For a 16 MiB grant on an individual uninstrumented instance, the compiler starts at 13,762,560 bytes and can request at most 46 additional pages. The source tool starts with all 256 pages. [Guest coverage instrumentation](../tests/guest_coverage.rs#L18) adds a page. Measure the unmodified binary separately when testing an initial allocation or the last available page.

## Compiler

The [memory map](../bootstrap/compiler.watt#L15) is shared by scanning, linking, code generation, suite generation and reporting. Later passes reuse space only after earlier values are dead.

| Owner in `bootstrap/compiler.watt` | Guard, units and role | Origin |
| --- | --- | --- |
| [Entry point](../bootstrap/compiler.watt#L9142), [`$input`](../bootstrap/compiler.watt#L332) | Up to 64 argv pointers and 3,584 string bytes in page zero. Input starts at 65,536 and ends before 1,048,576. One probe byte leaves **983,039 source bytes** across files read into that arena, including linked code and a merged suite. | `93c9291`, `5fdc7b7` added lower-bound diagnostics. |
| [`$scan`](../bootstrap/compiler.watt#L874), [`$instantiate`](../bootstrap/compiler.watt#L3211) | The scan starts at level zero and checks each token, including closing sentinels, against level 128. Each atom and each opening or closing token costs 16 bytes. Three reserved slots leave **131,069 tokens** in 2 MiB. Specialization also needs token space. The first excess byte or token proves a lower bound of 983,040 or 131,070 respectively. | `93c9291`, `552efe2`, `5fdc7b7` |
| [`$link`](../bootstrap/compiler.watt#L8119), [`$join`](../bootstrap/compiler.watt#L7730) | 64 live module records of 544 bytes. A type-only module can release a record. Path construction checks 512 bytes, including intermediate normalized names. Workspace confinement applies independently. | `e626e1a` |
| [`$bind`](../bootstrap/compiler.watt#L2890), [exports](../bootstrap/compiler.watt#L5893), [`$library-export`](../bootstrap/compiler.watt#L7791), [`$register-type`](../bootstrap/compiler.watt#L7921) | 4,096 entries per ordinary binding table with 8-byte records. Parameters and ordinary locals use the same local table. Exports, library aliases and registered signatures each encounter a 4,096 check. The 4,096-entry global and function lookup caches use 4-byte hints with a reverse search on collisions. | `93c9291`, `55ccc7a`, `7c1b86a` for caches |
| [`$parse-signature`](../bootstrap/compiler.watt#L6496), [`$frame`](../bootstrap/compiler.watt#L5180), [`$push`](../bootstrap/compiler.watt#L4731) | Two length bytes leave 126 parameter and result types combined in 128 bytes. Structured control and indirect calls share 128 frames of 128 bytes. The operand stack holds 65,536 words. A packed word uses 8 bits for the type and 24 for the producer token address. Moving tokens past `0xffffff` would lose that address. | `93c9291`, `bb458d0` for signatures and frames, `4afbfe7` for producer locations |
| [`$float-bits`](../bootstrap/compiler.watt#L1071), [`$mul-add`](../bootstrap/compiler.watt#L980) | Up to 768 mantissa digits and exponent magnitude 4,096. Exact rounding uses integer scratch at 40,000 and 44,000. Appending a carry requires at most 3,988 bytes already in use before the extra word. | `55ccc7a` |
| [`$limits`](../bootstrap/compiler.watt#L5928) | The original profile supported one memory and one table. The current profile allows up to 100 of each across both widths. Memory32 has a 65,536-page ceiling. [Table limits](../bootstrap/compiler.watt#L6019) use the selected unsigned address width. Both describe the target. Neither grants the target resources. | `93c9291`, `55ccc7a` |
| [`$semantics`](../bootstrap/compiler.watt#L3313), [`$rep`](../bootstrap/compiler.watt#L3044), [`$instantiate`](../bootstrap/compiler.watt#L3211) | Semantic IDs 2 through 123 give 122 descriptors of 64 bytes. Other IDs carry internal or scalar meanings. Internal v128 uses 128 and emits 123. A generic has up to 16 parameters. Growth needs a representation review alongside storage. | `552efe2`, `58cab67` |
| [`$bindings`](../bootstrap/compiler.watt#L3512) | 512 immutable sequence bindings and an 8,192 combined local check when adding generated locals and private scratch for `object.addr`. | `552efe2`, `6af79e4` for scratch |
| [`$reserve`](../bootstrap/compiler.watt#L2753) | A section has 262,144 encoded bytes, including framing emitted into that buffer. Section zero assembles into 8–12 MiB. Production and suite can share those **4,194,304 bytes** in one command. | `93c9291`, `1ab8fb4` |
| [`$map-site`](../bootstrap/compiler.watt#L707), [`$binding-site`](../bootstrap/compiler.watt#L7815) | 16,384 map sites of 16 bytes fit the retired 256 KiB code buffer. Row and column tables use one word each per token. A 12-byte binding location borrows the column table under a minimum of three tokens per binding. | `7daea97`, `255dbdc` |
| [`$new-probe`](../bootstrap/compiler.watt#L804), [`$probe-prefix`](../bootstrap/compiler.watt#L777) | 16,384 coverage flags, still subject to section space. Up to 4,097 candidate prefixes suffice against at most 4,096 user exports. | `d4382d8` |
| [`$detail-fits`](../bootstrap/compiler.watt#L135), [`$missing-import`](../bootstrap/compiler.watt#L322), [`$write-test-name`](../bootstrap/compiler.watt#L7300) | Diagnostic details use a 1,024-byte check plus final LF in scratch. Missing-import paths have a 900-byte check. The brief form uses 2,048 scratch bytes and abbreviates identifiers or directory prefixes over 64 bytes. Test target and label have a [507-byte check](../bootstrap/compiler.watt#L7413) before the complete 512-byte escaped export check including `test_` and suffixes. Check spelling, truncation and fallback collisions independently. | `32ef4be`, `fddf05e`, `bf55bee` |

### Case identities and report growth

* [Inline test extraction](../bootstrap/compiler.watt#L6688) keeps 4,096 pairs of token pointers for declaration ranges (`fe4ad0d`). It borrows the parsed tree through extraction and skips validated bodies.
* [`watt_test_cases` and `$case-table`](../bootstrap/compiler.watt#L7154) default to 1,024 cases (`0c7edb5`). `c748883` exposed the pre-start global for `WATT_TEST_CASES`. `3231afd` removed a 4,096 ceiling. `26263d2` sizes from the smaller of declaration demand and the host grant. Up to 1,024 uses 2,048 slots of 128 bytes, clearing 256 KiB. Larger bounds need `ceil(bound / 256)` pages, each with 512 slots. This keeps at least half the slots free before probes. A maximum positive u32 grant on a small suite therefore need not allocate a huge table.
* [Library case identity](../bootstrap/compiler.watt#L7154) uses 16,384 slots in the first 2 MiB of the assembly region before emission (`b007011`). The code relies on at least ten tokens per test. Increasing the token budget alone could invalidate the guarantee that probing finds a free slot.
* [`$extract`](../bootstrap/compiler.watt#L7647) and [`$extend-report`](../bootstrap/compiler.watt#L2720) start metadata in a retired 256 KiB section buffer (`8ce6aad`). On spill the compiler grows after the case allocation, relocates the report and its suite digest placeholder, then grows by pages. Test allocation denial on the first spill and on later growth before publishing outputs.

### Evidence and missing tests

[check-capacity](../scripts/check-capacity.mjs#L19) exercises typed CLI and WATTLE builds below, at and above both source and token limits, plus 1,000,000 bytes and 150,012 tokens. It compares valid outputs and preserves previous bytes on failure. [check-name-resolution](../scripts/check-name-resolution.mjs#L110) covers 1,200 helpers, 47 case locations, 1,024 cases, larger 4,096 and 4,608 grants and [sparse large grants](../scripts/check-name-resolution.mjs#L522). See also [CLI fuel](../tests/cli.rs#L1624), [host case settings](../tests/environment.rs#L512), [type IDs](../tests/guest_coverage.rs#L746), [large reports and framed data](../tests/guest_coverage.rs#L882), [library names](../scripts/check-library-bindings.mjs#L174) and [missing imports](../scripts/check-missing-import.mjs#L121).

The [staged measurements](#independent-sealed-staged-compiler-arena-checks)
cover aggregate linked input, repeated type-only imports, specialization
copies and escaped labels. The [C1 and C3 checks](#compiler-capacity-after-the-typed-reference-changes)
also exercised simultaneous scalar stack and signature demand and the
encoded data section. Test other section layouts separately. A 262,144-byte payload already exceeds the section once framed. Where another check always fires first, prove the bound and exercise the reservation primitive separately.

## Command transport, files and library

| Source owner | Guard, units and role | Origin |
| --- | --- | --- |
| [Shell `$arguments`](../bootstrap/shell.watt#L48), [line reader](../bootstrap/shell.watt#L2056) | 76 argv pointers with 3,584 bytes starting at 32,768. Interactive input allows 75 words and checks storage at 8,192–11,775, including room for termination. Quoting changes the stored length. Child vectors are separate, including [12 compiler](../bootstrap/shell.watt#L160) and [10 source](../bootstrap/shell.watt#L1160) pointers for those command builders. | `e626e1a`, `2eb5744` for the larger shell count, `0c7edb5` and `cff8415` for child vectors |
| [Index](../bootstrap/shell.watt#L1438), [author commands](../bootstrap/shell.watt#L1531) | Up to 64 files. Packed names and root length must fit the 3,571-byte difference between 36,864 and 40,435. Author commands stage eight `--use` pointers and accept 1–32 attempts. | `2eb5744`, `316eda3` |
| [REPL](../bootstrap/shell.watt#L1871), [help](../bootstrap/shell.watt#L760) | 3,500 expression bytes before wrapping in a module, also a 3,500-byte check on `:doc`. Disk help allows a 58-byte subcommand plus NUL and a 5-byte prefix. | `b6bb1b3`, `ce3e7d6`, `b799e6e` |
| [File tools](../bootstrap/tools.watt#L49), [`$stream`](../bootstrap/tools.watt#L217) | 64 arguments and 3,584 bytes. Reads use 32 KiB chunks until EOF. This chunk size permits larger files. Image creation counts bytes then streams again with u16 name and u32 content lengths. | `e626e1a`, `3317c20` for images |
| [Paths](../bootstrap/tools.watt#L90), [snapshots](../bootstrap/tools.watt#L179), [directory output](../bootstrap/tools.watt#L301) | Mount names up to 512 bytes. Snapshot chunks of 8,192 can expand sixfold into 49,152 bytes for JSON. Revision text takes 64 bytes. Directory creation checks 512 root bytes and 255 leaf bytes. | `19a944e`, `93c51ae`, `467d98b` |
| [Library argv](../bootstrap/library.watt#L323), [`$read_catalog`](../bootstrap/library.watt#L100), [`$append`](../bootstrap/library.watt#L160) | 2–5 arguments and 3,584 bytes. Catalog input has 4,194,304 bytes plus a one-byte overrun probe. The optional final LF counts before trimming. Path scratch has a 512-byte check. A host may need additional space for the request, tools and destination paths. | `f4a33dd` |

[Shell tests](../tests/guest_coverage.rs#L1865) exercise argument, usage and [REPL](../tests/guest_coverage.rs#L2236) errors. [Library tests](../tests/guest_coverage.rs#L2270) include search, export and conflict handling. Pair the widest accepted and first rejected vectors on both direct invocation and shell dispatch. Vary empty strings, multibyte names, quoting, extra flags, LF, short final chunks and a late install conflict. Verify the entire disk and revision on rejection. A shell launch count and an argv size are independent checks.

## Source tools

The [page map](../bootstrap/source.watt#L12) assigns the same pages to different operations. Adding nominal capacities across commands would double count memory.

| Owner in `bootstrap/source.watt` | Guard, units and role | Origin |
| --- | --- | --- |
| [Entry](../bootstrap/source.watt#L8686), [`$read_until` and `$reserve`](../bootstrap/source.watt#L312), [`$visit`](../bootstrap/source.watt#L3819) | 3–10 arguments and 3,584 bytes. Ordinary input and formatted output each have 4 MiB. Input reserves lookahead to detect excess. Page zero holds 256 list frames of 16 bytes. Indentation clamps at 512 spaces. | `dfc3a72`, `cff8415` for current argc |
| [`$record`](../bootstrap/source.watt#L576), [locals and instructions](../bootstrap/source.watt#L880) | Lint reuses formatter storage for 196,608 syntax nodes of 16 bytes, 32,768 local slots of 8 bytes per function and a block pointer per node. The 4,096 local hash buckets use chains. | `80079b4` |
| [`$remember`](../bootstrap/source.watt#L2865), [`$register`](../bootstrap/source.watt#L3045), [`$results`](../bootstrap/source.watt#L3451) | 65,536 comment spans of 16 bytes, 32,768 symbol records of 32 bytes, 1 MiB for decoded names and 1 MiB for one joined result signature including separators. 32,768 numeric function slots include specializations. [Numeric hover](../bootstrap/source.watt#L4852) returns no hit outside the index. | `828c69c`, `e1a0b69`, `0d50b05` |
| [JSON output](../bootstrap/source.watt#L26), [parameters](../bootstrap/source.watt#L3333), [implementation keys](../bootstrap/source.watt#L5599) | One closing word per node. The doc pass borrows tables, including 32,768 parameter slots in the function index. JSON and external declaration staging use the 4 MiB output region. Implementation keys borrow pages 66–191, with up to two tokens per node plus framing, spelling and padding. | `ce3e7d6`, `5494fda` |
| [`$omit`](../bootstrap/source.watt#L212) | `watt_lint_diagnostics` defaults to 100 for `WATT_LINT_DIAGNOSTICS`. Findings beyond the display grant still count, including supplemental input. This controls reporting independently of the doc and JSON buffers. | `fdd45a2` |
| [Duplicate snapshots](../bootstrap/source.watt#L6196), [`$duplicates`](../bootstrap/source.watt#L6364) | At least two distinct LF-separated paths within argv. Names, file bytes and 16 bytes per file share 4 MiB. Output reuses input. Keys share another 4 MiB with 64-byte rows. Two 65,536-bucket word tables take 512 KiB. | `4aa0fbd` |
| [Binding evidence](../bootstrap/source.watt#L5802), [declarations](../bootstrap/source.watt#L6015), [folded control](../bootstrap/source.watt#L6040) | Up to 4 MiB per optional `.bound` input. Parameters and locals share 65,536 words. Outer regions require 20 bytes each between 8,519,680 and 10,551,296, at most 101,580 complete records before other limits. Check the return of zero on exhaustion and distinguish skipped functions from exact matches. | `0b6d9b8`, `8f20f86`, `3498227`, `55c883a` |
| [Origins](../bootstrap/source.watt#L7406), [helpers](../bootstrap/source.watt#L7496), [lowering](../bootstrap/source.watt#L8247) | 1,024 helper records of 16 bytes, shared with pipelines. There are 2,048 origin records of 24 bytes, with a 1,024 check before appending helpers. [Expansion reporting](../bootstrap/source.watt#L8109) copies up to 4 MiB to 7,471,104 before escaping, ending exactly at helper storage. | `66f0043` |
| [Stage names](../bootstrap/source.watt#L7677), [pipelines](../bootstrap/source.watt#L7926), [prefix search](../bootstrap/source.watt#L7772) | Stage ID token up to 256 bytes. Pipeline syntax accepts 1–64 i32 values. Pending pipelines have 1,024 pointers. Prefix search reuses those 4,096 bytes and relies on the 4 MiB input bound to exclude all candidate names being taken. | `ed88069`, `c32afe3` |
| [Edits](../bootstrap/source.watt#L8401), [values](../bootstrap/source.watt#L8498), [patches](../bootstrap/source.watt#L8637) | 1–256 edits of 64 bytes per descriptor. Each replacement has a 65,536-byte check. Slices, index and result share what remains of 4 MiB after 16 KiB of descriptors. The revision is 64 bytes. | `e398603` |
| [`$explain_limit`](../bootstrap/source.watt#L6647), [`$keep_fragment`](../bootstrap/source.watt#L6692), [`$grow_excerpt`](../bootstrap/source.watt#L4100) | `watt_explain_bytes` defaults to 8,192 for `WATT_EXPLAIN_BYTES`. Charge the encoded instructions and JSON excluding the outer header. Stream 64 KiB reads with a byte for a final CR. Retain the selection and question from 131,072, leaving 22 bytes for framing. Additional encoded output can grow to a page-rounded end of at most `0xffff0000` subject to actual memory. A failed grow reveals current capacity only. | `98f3396`, `d0071e7`, `b85514d` |
| [Author request](../bootstrap/source.watt#L6841), [turns](../bootstrap/source.watt#L6959) | The indexed prompt has its own fixed 8,192 encoded bytes. A turn carries 1–8,192 prompt bytes and a 64-byte fingerprint. Attempts are 1–32 including interrupted turns. Retry can drop an oversized quoted reply. An empty next prompt stops the sequence. | `72f440f`, `316eda3` |

[Lint and external declarations](../tests/environment.rs#L5988), [100/101 findings](../tests/guest_coverage.rs#L4579), [duplicate detection](../tests/duplicates-qa.cjs#L349), [pipelines](../tests/guest_coverage.rs#L3761), [patch rollback](../tests/environment.rs#L5344) and [author turns](../tests/guest_coverage.rs#L4241) exercise different lifetimes. [Explanation cases](../tests/environment.rs#L6308) include the exact grant, one less, a maximum grant, more than 4 MiB of input and 2,400,000 tabs denied at 16,777,216 bytes and allowed at 17,039,360. Use scripted replies only. The [additional source cases](#formatter-names-and-expansion) exercise formatter output, decoded symbol storage, the last legal macro helper and six-byte JSON escapes. Still isolate the other borrowed regions, mixed pipeline and macro demand, repeated hash collisions, and a valid request immediately after a rejected edit or failed growth in the source tool.

## Editor

[Field operations](../bootstrap/editor.watt#L919) and the language server have separate lifetimes. Apply the checks to the owning instance.

| Owner in `bootstrap/editor.watt` | Guard, units and role | Origin |
| --- | --- | --- |
| [Fields](../bootstrap/editor.watt#L933), [`$find`](../bootstrap/editor.watt#L970), [`$read` and `$replace`](../bootstrap/editor.watt#L997) | 64 KiB staging each for ID and value. Original fields share 4 MiB including 12-byte record headers. Replacement bytes have a separate 4 MiB and 256 descriptors of 12 bytes. The instance can issue 256 handles. Release never recycles authority. Reading charges length plus one against 4 MiB so even empty values make progress toward exhaustion. | `1b2e535` |
| [`$body_size` and `$header`](../bootstrap/editor.watt#L61) | A staged header line is 1–65,536 bytes including LF. Positive Content-Length is at most 8,388,608 bytes. The [host](../bootstrap/source-tools.md#L478) can impose a smaller total header budget (`WATT_LSP_HEADER_BYTES` defaults to 8,192) and body budget (`WATT_LSP_BODY_BYTES` defaults to 8 MiB). | `9cd9485`, `8c1839e` |
| [Lookup](../bootstrap/editor.watt#L374), [reservation](../bootstrap/editor.watt#L422), [change](../bootstrap/editor.watt#L832) | 256 live document slots of 24 bytes each. Total URI plus document bytes after replacement must fit 8 MiB. Close compacts storage. Lookup and change use 65,536-byte chunks. A change offset has an 8 MiB bound. | `a25d6de`, `4aab32c`, `1a85a7b` |
| [JSON containers](../bootstrap/editor.watt#L684), [requests](../bootstrap/editor.watt#L752), [hover](../bootstrap/editor.watt#L779) | Check enclosing depth below 127 when descending into nested containers. Test both objects and arrays in otherwise legal messages. | `59827f6`, `548910f` |

[Guest editor tests](../tests/guest_coverage.rs#L4752) and [host sessions](../tests/environment.rs#L5928) exercise protocol and storage checks. Separate an oversized single frame from a valid frame overflowing the aggregate document store. Check equal-size replacement at capacity, release and stale handles, 256 versus 257 issued handles, a failed resize followed by lookup, and a close and reopen across a UTF-8 or CRLF chunk boundary.

## Benchmarks and profiling

The [measurement contract](../bootstrap/measure.md) separates preparation, timed calls, captured events and serialization. Each stage can stop first.

| Source owner | Guard, units and role | Origin |
| --- | --- | --- |
| [Compiler benchmark declarations](../bootstrap/compiler.watt#L6812), [driver `$allowed`](../bootstrap/measure.watt#L118) | 32 declarations of 24 bytes, names 1–128 bytes. Before multiplying, require 1–32 cases, 1–1,000,000 iterations and 1–31 samples. Product at most 10,000,000 timed calls. The individual checks keep the product within i32. | `2e59ea7`, `3590e30` |
| [Preparation](../bootstrap/measure.watt#L139), [sample storage](../bootstrap/measure.watt#L163) | Up to 4,000,000 bytes for precomputed i32 inputs. 31 f64 observations take 248 bytes plus a separate scratch array. Defaults are seed 42, seven batches of 1,000 calls after 32 warmup calls per case. | `3590e30`, `a8f5ff7` |
| [`$locations`](../bootstrap/measure.watt#L288) | Mapped input from 38 bytes through 2 MiB. Validate 1–64 paths of up to 512 bytes and at most 16,384 source sites. This reader must agree with the compiler's writer. | `7daea97` |
| [Rewrite](../bootstrap/measure.watt#L1221), [instruction sites](../bootstrap/measure.watt#L673) | Up to 1 MiB of validated input. Require at least one and at most 16,384 sites of 16 bytes each starting at 1 MiB. The rewritten code section has 786,432 scratch bytes from 1,310,720 to 2,097,152. The final module uses the 1,902,848-byte pprof output range in a separate pass. | `bbfcd11` |
| [`$capture`](../bootstrap/measure.watt#L1399), [`$attribute`](../bootstrap/measure.watt#L1435) | Site IDs 0–16,383, calls add 16,384, return is 32,768. Track 16,384 caller slots. A sample retains the nearest 64 frames including the leaf. Attribution accepts 2 MiB input, 16,384 sites, 4,096 stacks and 64 frames each. The WATTLE host setting [`WATT_PROFILE_TICKS`](../bootstrap/measure.md#L181) defaults to 4,096 requests. A tick may yield no stack. | `fc5d4dc`, `c964ced` |
| [`$pprof`](../bootstrap/measure.watt#L1479), [`$reserve`](../bootstrap/measure.watt#L1274) | Encoder input up to 2 MiB with 32-byte instruction records, functions at most the site count and at most 4,096 stacks. Output has 1,902,848 bytes from 2,097,152 to 4,000,000. Discard output on a trap. | `eb49d9e` |

Use [square](../examples/measure/square.watt) and [profile](../examples/measure/profile.watt) with the [guest driver cases](../tests/guest_coverage.rs#L5498), [long benchmark names](../tests/environment.rs#L2615) and [resource settings](../scripts/check-resource-settings.mjs#L399). Isolate each dimension and the product, including 10 cases × 1,000,000 iterations × one sample. Check truncation of a captured 65th frame separately from rejection of an encoded 65-frame stack. Check exactly full output and one more encoded byte, map path and event ID boundaries, malformed records, counters alone, sampled and unsampled execution, and unchanged saved reports on failure.

## Verification and measurement plan

**Workload.** At `390fb86` the seven checked-in bootstrap programs total 1,004,376 bytes. [Source tools](../bootstrap/source.watt) alone use 381,226 bytes and the compiler uses 341,720. They compile as separate inputs. Their sum cannot establish that a single linked source of that size fits. Use the real [bootstrap sequence](../scripts/bootstrap.sh), [linked entry](../examples/link/src/main.watt), the largest source tool, a case-heavy suite and the public measurement examples as controls. Add generated fixtures that vary just one count, byte length or expansion ratio. Record the first constraining layer for each. A result blocked earlier by the shell cannot prove a compiler limit. Label the typed CLI route separately from running C3 under WATTLE. Retain the [16 generation pairs](../bootstrap/README.md#L79), verdicts 1, 1 and 0, and the independent WASI rebuild with transfers limited to 257 bytes.

**Settings.** The three pre-start mutable grants above accept positive u32 values from a trusted host. Leave them at guest defaults on independent WASI unless the host explicitly sets them. Check default, lower, higher, zero, maximum and out-of-range settings at the appropriate boundary. Compare a small actual demand under a large grant with the same demand under the default. Neither source text, shell input nor a tool request can authorize a larger host grant. Keep deployment memory, execution, I/O and workspace controls active throughout.

**Paired measurements.** If a generic policy becomes optional after review, compare disabled and enabled on the same isolated workload. Label current fixed checks as fixed. Never disable a bounds check or simulate the absence of a quota by silently increasing a deployment grant.

1. Pin source, guest and runtime digests, compiler generation, host settings, workload seed, CPU affinity, concurrency and cache state. Use fresh acceptance runs. Separate instantiation, first call, repeated execution and serialization. Alternate pair order and record all repetitions, warmups and failures. Reuse one evidence set for development and QA.
2. Measure monotonic wall time and process-tree user and system CPU time. Record peak resident set size (RSS), sampling interval, host memory pressure, starting and peak guest pages, requested and granted pages and failed grows. Count allocation calls, allocated and live bytes, bytes copied, moved and cleared by phase. Separate host allocations from guest page counts and fixed-buffer reuse. Mark unavailable counters explicitly. Collect intrusive tracing separately and quantify its overhead with the same inputs.
3. Publish raw observations, median, p95 with sample count, paired deltas, bytes per second and completed tokens, cases or requests per second. Derive rates from completed units and wall time. Report rejection latency and partial work separately. Compare exit status, diagnostics, source offsets, production and suite bytes, disk revision and report contents before interpreting speed. Exclude only documented timing fields from deterministic comparisons.

**Progress and recovery.** Include a valid short-transfer stream, EOF before completion, a write returning success with zero bytes, an import that stalls, repeated empty edits or reads, and a loop without I/O. [Compiler writes](../bootstrap/compiler.watt#L100), [file writes](../bootstrap/tools.watt#L62) and [source output](../bootstrap/source.watt#L126) must advance or stop. A zero-byte read can denote EOF. Verify truncated frames fail rather than retrying forever. Use host fuel for guest loops and an independent cancellable deadline for a blocked host import. The [Wasm deadline](../bootstrap/README.md#L73) alone does not interrupt blocking host I/O. See [loop control](../tests/cli.rs#L628), [editor interruption](../tests/environment.rs#L5402) and [resource tests](../scripts/check-resource-settings.mjs). Exercise denied initial memory, denied growth, a real trap and a subsequent clean request. Require bounded termination, the correct failure category and preservation of pre-existing files, reports, unsaved documents and unrelated owners' data.

## Path to actual capacity

1. Keep representation, grammar, protocol and authority checks explicit. For a generic workload limit, the design target is off by default or the actual maximum supported by the environment. A deployment may still require an explicit safety limit. Any change to a default, grant or exposed setting needs a separate policy decision.
2. First separate live storage from reused scratch. Use checked size and alignment arithmetic before converting a count or byte offset to i32. A full memory32 has 65,536 pages and its exclusive end is 4,294,967,296 bytes. Shifting that page count left by 16 in i32 would wrap to zero. Account for lookahead, sentinels, framing and concurrent live regions. Bound all probes even if previously guaranteed spare slots disappear.
3. Prefer streaming for independent chunks. For retained data, reserve only actual demand, use relocatable offsets or distinct page ranges, and detect failed growth before changing live state. Refresh host views after growth. Preserve aliases, source locations, case identities, field authority and digest positions. Review packed addresses, hash slack, event IDs and both sides of each serialized format before changing widths or counts.
4. Test the smallest usable allocation, one page less, exhaustion during expansion and recovery under the original grant. Require deterministic C2/C3 equality and the independent WASI rebuild, unchanged accepted outputs, located diagnostics on rejection and transaction rollback. Record narrower host outcomes separately. No grant, guest ABI or runtime behavior changes in this audit.

## Compiler additions after the original inventory

This supplement reviews two changes at `73ff24d`. The inventory above describes `390fb86`. As of `73ff24d`, the guest compiler has a third page allocation path in addition to the case table and report. Both boundaries below belong to the compiler instance. Neither determines the memory available to a program it produces.

### Declared types and exception tags

In `eed98ba`, [tag payloads](../bootstrap/compiler.watt#L6539) began sharing the [signature arena](../bootstrap/compiler.watt#L7886) with declared function types. Each live declaration consumes 128 bytes at `[7,800,000, 8,324,288)`, even when multiple payloads are equal. Only type declarations advance the visible type index. A [type-only dependency](../bootstrap/compiler.watt#L8065) restores the arena cursor on return. The [limit check](../bootstrap/compiler.watt#L124) rejects reservation 4,097 before advancing that cursor. It reports `compiler: capacity exceeded` and exits with status 2.

Tag indices have their own 4,096 eight-byte slots at `[7,620,000, 7,652,768)`. The preceding section 13 storage begins at 7,602,176. The guest emits at most four bytes per defined tag there, including its type index. At 4,096 definitions that leaves at least 1,440 bytes before the first slot. The generic 256 KiB section guard alone would allow an overlap.

### Branch hint records

In `63e383d`, [branch hint storage](../bootstrap/compiler.watt#L8947) began at the end of the compiler's current memory. Each recorded function row takes two four-byte words for index and count, even for an explicit empty row. Each [recorded site](../bootstrap/compiler.watt#L9004) adds one four-byte word containing the emitted opcode offset shifted left by one bit and the hint value in the low bit. Type-only bodies add no runtime records. This layout is separate from the variable-length [encoded metadata](../bootstrap/compiler.watt#L9023).

The guest requests one 65,536-byte page before the first word and before each word that crosses into a new page. A failed request exits with the same capacity error before storing that word. The [case table](../bootstrap/compiler.watt#L7154) and [report](../bootstrap/compiler.watt#L2720) use the later memory size. For one recorded row the first page holds exactly 16,382 sites.

### Reproduce the two boundaries

Use Node.js 24 and trusted, **uninstrumented** C1 and C3 binaries built from the same source. The [standalone probe](../scripts/check-guest-arenas.mjs) starts a fresh WASI instance per request. The second command requires V8's test process page ceiling. It changes no compiler bytes or deployment settings.

```sh
node --no-experimental-wasm-legacy-eh scripts/check-guest-arenas.mjs target/bootstrap/c1.wasm target/bootstrap/c3.wasm
node --no-experimental-wasm-legacy-eh --wasm-max-mem-pages=211 scripts/check-guest-arenas.mjs target/bootstrap/c1.wasm target/bootstrap/c3.wasm
```

| Input in request order | Expected compiler behavior |
| --- | --- |
| One declared type with 4,094, 4,095 and 4,096 empty tags, then just 4,096 tags | Accept, accept, reject, accept. Removing the single type frees the last signature slot. All four stay at 210 pages. |
| One raw hint row with 16,381, 16,382 and 16,383 sites | Accept all three. The records occupy 65,532, 65,536 and 65,540 bytes. The compiler finishes at 211, 211 and 212 pages. |
| With a 211-page process ceiling, one row with 16,382, 16,383 and 1 site | Accept, reject the second page request, accept. All three finish at 211 pages. |

The hint source repeats `i32.const 0 if end` in a single function with no locals. Each repetition emits five bytes, so the first `if` is at body offset 3 and successive sites are five bytes apart. A raw custom section keeps the source and token arenas below their limits. The probe checks the emitted body and every hint byte. It compares the two generations' outputs, checks the previous valid output after either rejection and uses the same output path for the next build. Recovery is a new compiler instance in the same private directory. On 29 December 2026 both runs matched these predictions with Node.js 24.24.0. All seven ordinary pairs and all three restricted pairs matched between C1 and C3. Rejection left the previous output intact and the next fresh instance succeeded. The valid hint cases used 211, 211 and 212 pages respectively. The 211-page process rejected the last case and accepted a single site on recovery.

| Input | SHA-256 |
| --- | --- |
| Compiler source | `5a3164804db9b7e1b686144a850ab4656b9ebdc55c5a9635fd126f14d83266fc` |
| C1 | `58a12773d2a2cbf08a9ac2be29740e53edcc0226874f63a107f40ff56e831b86` |
| C3 | `fb3dbcd030653f37f224cda0055c5c9eef2cc1ee3ac4aad1080efeb2fff0d009` |

Initial and final page counts do not measure host allocations, copying or resident memory.

## Independent sealed staged compiler arena checks

The [small diagnostic](../tests/studio-io/compiler-arena-capacity.mjs)
was run against the reviewed Studio staged guest compiler at
`c34a1a6` (SHA-256
`6fe1077e193fa1dcf81cc852eea7616a3dfac944ae870eb5d8d7b7630cb9ee22`).
The stage builds this compiler using the native seed. At `83336e8` the relevant
signature, frame, operand stack, source and module guards remained
unchanged. The compiler source differed by a name-lookup optimization.
The separate native raw-WAT control used the reviewed CLI at
`bcc78c9` (SHA-256
`117c9b675c1dc4d732da5965dd7758dfa3b40ff42ef0d17359e1d00e60074899`).

| Guest demand | Accepted | First rejected |
| --- | --- | --- |
| Parameter count / combined parameter and result vector / declared type | 125, 126 | 127 |
| Structured control frames in flat syntax | 127, 128 | 129 |
| Distinct live linked modules, including root | 63, 64 | 65 |
| Linked source bytes across root and dependency | 983,038; 983,039 | 983,040 |
| Linked tokens across root and dependency | 131,068; 131,069 | 131,070 |
| Operand stack words with a 126-result signature | 65,535; 65,536 | 65,537 |

The signature, frame, module and two linked cases used an earlier
revision of the probe (SHA-256
`0212f54f32c796ea3dc22ad6ba728ec641736643289731dda2d3b61e8027ea8e`).
The guest operand-stack run used
`791ae2866e0543efef08f3c281e116cddbd922192f0e64d648fd2613f4b77f96`.
Only the separate native stack control used the combined script
`5d426bc0fa8b04da2206595f997480443b25945578f7827674067765cf1211e8`.
These runs share the same staged compiler digest.

All six guest scopes matched the expected results, including seven
capacity rejections with exact prior output preserved in the first
five scopes and one further operand-stack rejection. The source and
token rejections retained the dependency-specific diagnostics.
The small accepted artifacts independently validated and executed;
the large operand-stack outputs were independently validated.
The operand-stack sources used only 67,006–67,012 tokens, ruling out
the earlier token guard. Native raw WAT accepted the guest's
127-type combined signature and 65,537-word stack control, with
reference V8 validation. The fixed guest arenas account for both limits.

### Additional staged compiler measurements

Four further probes used the same `c34a1a6` compiler and Node.js 24.24.0.
Each guest request started a fresh instance in the same private directory
as its predecessor. All 19 guest requests started and ended at 210 pages.
The [receipts](resource-boundaries.md#historical-capacity-receipts) also
include one native raw-WAT control. Each scope rejected one input, retained
the previous outputs and accepted the next valid request.

| Scope | Observed boundary and control |
| --- | --- |
| Sequential type-only imports | 63, 64 and 65 distinct dependencies produced identical Wasm with two local functions, no runtime imports and a single export returning 42. Linking the first function after 65 type-only imports produced three functions and returned 43. The 65th mismatched signature failed at byte 5,273. Recovery reproduced the linked binary. The earlier 64-module boundary counts **live** modules. |
| Encoded data | An active data segment for memory zero used one flag byte, three initializer bytes and five length bytes. Payloads of 262,134 and 262,135 bytes fit. The latter exactly filled the 262,144-byte arena. Final assembly added a one-byte vector count. A 262,136-byte payload failed with `compiler: capacity exceeded`. The `bcc78c9` CLI accepted the same source with a shorter length encoding. On all accepted data fixtures the probe compared the segment and initialized memory byte for byte, checked the next zero byte and called the export for 42. |
| Escaped test names | The target contained `#`, `@`, `%` and `é`. Escaping yielded 511, 512 and 513 UTF-8 bytes from combined raw names of 172, 173 and 174 bytes. The first two suites matched the case record and returned 1 for a program result of 42. The third input changed the body and expectation to 43. It failed at byte 45, preserving the previous module, suite and JSON. Recovery reproduced all three. |
| Specialization | Four distinct scalar arguments copied a 26,015-token generic body four times. An equivalent i32 alias reused the same function. The 27,008-, 27,009- and 27,010-token inputs therefore needed 131,068, 131,069 and 131,070 tokens. The first two passed and executed all four identities. The third failed. Replacing `f64` with a cached `i32` kept the 108,067 source bytes and 27,010 source tokens, required only 105,055 tokens in total and passed. |

At 16 bytes per token, the four template copies account for 1,664,960
logical bytes and the three copies for 1,248,720. The probe derives
these counts from the fixture. Physical memory traffic, extra mapping
work and host allocation remain separate questions.

## Compiler capacity after the typed reference changes

On 29 December 2026 the [capacity probe](../tests/studio-io/compiler-arena-capacity.mjs)
from `513e88d` checked C1 and C3 from `8b5018f`. The native seed built C1
with the build cache disabled. Node.js 24.24.0 ran C1 and then C2 under
WASI to produce C2 and C3. C2 and C3 matched byte for byte.

| Demand in each generation | Accepted | First rejected | Native raw-WAT control |
| --- | --- | --- | --- |
| Parameters, no results | 125, 126 | 127 | — |
| Inline signature, 64 parameters | 61, 62 results | 63 results | Accepted 64 + 63 |
| Declared type, 64 parameters | 61, 62 results | 63 results | — |
| Operand stack words | 65,535 and 65,536 | 65,537 | Accepted 65,537 |
| Encoded data segment bytes | 262,143 and 262,144 | 262,145 | Accepted the same 262,136-byte payload |

Each row contributed four cases per generation. The third input exited
with status 2 and `compiler: capacity exceeded`, preserving the second
input's output. A fresh instance then built a small module at the same
path and its export returned 123. Those five recoveries count toward
the 15 successes in each set of 20. Both sets agreed on source and
output hashes, statuses and diagnostics. Every guest instance started
and ended at 210 pages.

The three C0 controls used the exact rejected source bytes. V8 validated
all accepted modules. The signature checks ran the exports and verified
every result. The data checks compared the encoded segment and initialized
memory, then called the export for 42. The large stack modules were
validated without executing their exports. The stack fixture used 520
calls with 126 results each, staying below the token limit.

At `0a0c7d4` the only change to `bootstrap/compiler.watt` since `8b5018f`
was indentation. The new native build produced identical C1 bytes, and
a separate WASI rebuild reproduced C2 and C3. The [recorded inputs and
outputs](resource-boundaries.md#compiler-capacity-receipts) therefore
apply to the same guest binaries. The three native controls ran only
with the earlier CLI.

The compiler now packs a 15-bit type and a 17-bit producer index into
each operand word. The fixtures use scalar i32 values. They exercise
the stack depth and the 126-value signature limit but never request
the 33 additional pages for concrete reference signatures.

### Typed reference allocation

A [separate probe](../tests/studio-io/README.md#typed-compiler-page-limits)
used C1 and C3 from `0a0c7d4`. Each started at 210 pages. V8 limited
linear memory in a separate Node.js 24.24.0 process per ceiling. The
table gives the final page count on success and the last attained count
before each denial. The scalar control stayed at 210 pages in every run.

| Maximum pages | `call_ref` and `return_call_ref` | `call_ref` with a non-nullable local |
| ---: | --- | --- |
| 242 | Denied at 210 | Denied at 210 |
| 243 or 246 | Denied at 243 | Denied at 243 |
| 247 | 247 | Denied at 247 |
| 248 or 249 | 247 | 248 |

The [wide signature IDs](../bootstrap/compiler.watt#L4133) require
33 pages on first use. The [initial canonical table](../bootstrap/compiler.watt#L4311)
adds four, and [local initialization tracking](../bootstrap/compiler.watt#L4658)
adds one. These allocations account for the three observed steps.
The compiler source and [fixture](../tests/typed-references/ordinary.txt)
remained byte-identical through `d23aa64`.

C1 and C3 agreed on all 34 request pairs, including output digests.
All 20 denials returned status 2 and `compiler: capacity exceeded`
with empty stdout, unchanged input and intact prior output. A fresh
instance then compiled the scalar control under the same ceiling.
Those 20 recoveries count toward the 48 successes. Every successful
module validated and returned 41 for the scalar or 42 for a typed case.
The counts measure 64 KiB pages. Full memory64 segment encoding, physical copy
volume and host memory usage are separate from these page counts.

### Canonical record growth

The [separate canonical record probe](../tests/studio-io/typed-compiler-page-ceiling.mjs)
ran 42 requests (34 successes, eight expected denials) in 0.696 s overall
on the same C1 and C3 artifacts, including the dynamic record-growth boundary.

| External ceiling (pages) | Scalar | First typed reference | Root plus 186 or 187 dependent records |
| --- | --- | --- | --- |
| 242 | 210 | Denied at 210 | — |
| 243 or 246 | 210 | Denied at 243 | — |
| 247 | 210 | 247 | 186 fits at 247, 187 denied at 247 |
| 248 | 210 | 247 | 186 at 247, 187 at 248 |

The lazy signature cells consume 33 pages, followed by four initial
canonical pages containing a 49,152-byte record area. The constructed
root record uses 14 bytes and each dependent record 264 bytes.
The two chains require 49,118 and 49,382 bytes respectively.
Adding the 187th dependent record at 247 pages left the previous output byte-identical.
Both chains that fit validated and returned 1 for an explicitly null
reference. Ordinary and typed compilations recovered in new instances.
C1 and C3 matched status, initial and final pages, diagnostics and
output bytes for every case. The sealed run manifest SHA-256 is
`335c75cc0cb0ab9776951f287e30940992a1f756f7470d1140f0c2f8b8a33c4a`.
The `cap-247.jsonl` and `cap-248.jsonl` receipts have SHA-256 values
`75004684e4eb73462fdc109cd8f6a5f7a3a68bcd91b514f4c9ff76b08adf9c65`
and `1f72511512230fa0345b2b89c496409552ce6f27996748bec1e707e6b971bff0`.

To repeat this measurement, use the exact compiler revision for
`PIN`, its two compiler paths for `C1` and `C3` and a private empty
directory for `SCRATCH`.

```sh
for cap in 242 243 246 247 248; do
    mkdir -m 700 "$SCRATCH/cap-$cap"
    timeout -k 1s 5s node --wasm-max-mem-pages="$cap" \
      tests/studio-io/typed-compiler-page-ceiling.mjs "$PIN" "$C1" "$C3" \
      "$SCRATCH/cap-$cap" > "$SCRATCH/cap-$cap.jsonl" || exit 1
done
```

## Measured command and source limits

The [sealed guest checks](../tests/studio-io/README.md#sealed-shell-and-library-transport-boundaries)
used fresh instances of the library, shell and source tools from `07fa0d1`.
The 44 inputs used bounded synthetic WASI reads and writes. The shell
recorded launch vectors and received scripted return codes. No child
process ran. The three guest sources still matched at `d4685bf`.

| Guest and resource | Accepted | First rejected |
| --- | --- | --- |
| Library catalog input including any terminal LF | 4,194,303 and 4,194,304 bytes | 4,194,305 bytes |
| Library combined UTF-8 catalog path | 511 and 512 bytes | 513 bytes |
| Library or shell argument vector including NULs | 3,583 and 3,584 bytes | 3,585 bytes |
| Shell direct argument count including the program name | 75 and 76 | 77 |
| Interactive words | 74 and 75 | 76 |
| Interactive line bytes before LF | 3,582 and 3,583 | 3,584 |
| Source input | 4,194,303 and 4,194,304 bytes | 4,194,305 bytes |
| Source syntax nodes | 196,607 and 196,608 | 196,609 |
| Individual line comments | 65,535 and 65,536 | 65,537 |
| Nesting depth including module and function | 255 and 256 | 257 |

With 257-byte transfers the exact catalog took 16,322 reads including EOF.
Export appended LF when the full catalog lacked it. The exact source
round trip took 16,321 writes. A successful write reporting zero bytes
caused both guests to stop after one attempt. A fresh request then
succeeded. The Studio outer frame and real filesystem names have
separate limits.

### Formatter, names and expansion

[Sixteen further calls](../tests/studio-io/README.md#source-tool-buffer-boundaries)
used the same `07fa0d1` source tool. Each row varied one demand while
keeping the file under 4 MiB. The input file was virtual. The driver
checked the complete output bytes and every writable open.

| Resource | Accepted | First rejected |
| --- | --- | --- |
| [Formatted file](../bootstrap/source.watt#L3873), bytes | 4,194,303 and 4,194,304 | 4,194,305 |
| [Decoded names](../bootstrap/source.watt#L3005) including generated suffixes, bytes | 1,048,575 and 1,048,576 | 1,048,577 |
| [Macro helpers](../bootstrap/source.watt#L7496) | 1,023 and 1,024 | 1,025 |
| [Escaped expansion report](../bootstrap/source.watt#L8109), bytes | 4,194,303 and 4,194,304 | 4,194,305 |

* `fmt --write` indented a UTF-8 comment by two spaces and preserved
  CRLF. At the limit it rewrote a 4,194,302-byte input. With one more
  input byte it refused before opening the destination for writing.
* `doc` decoded an export containing `λ` and `\41`. The raw token
  fit even at excess. Adding `#1`, `#2` and `#3` for three anonymous
  functions isolated the [last suffix](../bootstrap/source.watt#L3034).
* `expand` erased and appended one function per macro without calls or
  pipelines. The 1,024 macros used all 2,048 origin records. The
  445,542-byte result matched the expected text and every span.
* A second `expand` input used [six-byte escapes](../bootstrap/source.watt#L4150)
  for tabs. Just 699,054 input bytes filled the complete 4 MiB JSON
  report including its final LF.

All four excesses returned status 2 and `Source tool capacity exceeded.`
with empty stdout. The tool never opened a writable file in those cases.
The input stayed intact and the next small request succeeded in a fresh
instance each time. These checks cover guest buffers
and the guest's choice of when to open a file. Real disk transactions
and recovery inside a live editor require their own checks.
