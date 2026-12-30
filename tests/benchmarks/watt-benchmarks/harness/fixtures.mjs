// Reproduces the four upstream fixtures. Adapted from Anomaly's bench/wasm/run.mjs (MIT, see blood/LICENSE).
import {readFileSync,writeFileSync,mkdirSync} from 'node:fs';
import {createHash} from 'node:crypto';
import assert from 'node:assert/strict';
const MASK=(1n<<64n)-1n;
const NEEDLES = [
  'GET /api/v1/users', 'POST /api/v1/orders', '401 Unauthorized', '500 Internal Server Error',
  'timeout after', 'connection reset', 'cache miss', 'TLS handshake', 'rate limit',
  'permission denied', 'not found', 'invalid token', 'cold start', 'queue depth', 'heap grow',
  'checksum mismatch',
];
const LEVELS = ['info', 'warn', 'error', 'debug'];
const FILLER = ['amber', 'birch', 'cedar', 'dune', 'ember', 'fern', 'gale', 'harbor', 'iris', 'juno'];

const CSV_ROWS = 18000;
const NDJSON_ROWS = 64000;
const REGEX_LINES = 50609;

function csvLine(i) {
  const d2 = String(i % 100).padStart(2, '0');
  return `${i},"name, ${i % 997}","say ""hi"" ${i % 13}",note-${i % 250},${i % 1000}.${d2}\r\n`;
}
function regexLine(i) {
  const mm = String(i % 60).padStart(2, '0');
  const ss = String((i * 7) % 60).padStart(2, '0');
  const ms = String((i * 13) % 1000).padStart(3, '0');
  const level = LEVELS[i % 4];
  const fill = `${FILLER[i % 10]} ${FILLER[(i * 3) % 10]} ${FILLER[(i * 7) % 10]} ${FILLER[(i * 11) % 10]}`;
  const hit = i % 37 === 0 ? `${NEEDLES[(i / 37) % 16]} ` : '';
  return `2026-12-09T10:${mm}:${ss}.${ms}Z level=${level} svc=api-${i % 17} msg=${fill} ${hit}dur=${i % 500}ms id=${i}\n`;
}
function ndjsonLine(i) {
  const level = LEVELS[i % 4];
  const msg = `${FILLER[i % 10]} ${FILLER[(i * 3) % 10]} ${FILLER[(i * 7) % 10]} ${FILLER[(i * 11) % 10]} ${FILLER[(i * 13) % 10]} #${i % 977}`;
  return `{"id":${i},"ts":${1765000000 + i},"level":"${level}","msg":"${msg}","lat":${100 + (i % 4000)}}\n`;
}

function buildText(lines) {
  // A generator can be walked once: materialize before the two passes (length, then bytes).
  const all = [...lines];
  let n = 0;
  for (const s of all) n += s.length;
  const b = Buffer.allocUnsafe(n);
  let at = 0;
  for (const s of all) { b.write(s, at, 'latin1'); at += s.length; }
  return b;
}

function* csvLines() { yield 'id,name,city,note,amount\r\n'; for (let i = 0; i < CSV_ROWS; i++) yield csvLine(i); }
function* regexLines() { for (let i = 0; i < REGEX_LINES; i++) yield regexLine(i); }
function* ndjsonLines() { for (let i = 0; i < NDJSON_ROWS; i++) yield ndjsonLine(i); }

function buildRand4mb() {
  const b = Buffer.allocUnsafe(4194304);
  let s = 0x9e3779b97f4a7c15n;
  for (let i = 0; i < 524288; i++) {
    s = (s ^ (s >> 12n)) & MASK; s = (s ^ (s << 25n)) & MASK; s = (s ^ (s >> 27n)) & MASK;
    b.writeBigUInt64LE((s * 0x2545f4914f6cdd1dn) & MASK, i * 8);
  }
  return b;
}

const sha256 = (b) => createHash('sha256').update(b).digest('hex');

const FIXTURES = {
  'csv_18k.csv': { build: () => buildText(csvLines()) },
  'rand_4mb.bin': { build: buildRand4mb },
  'regex_corpus.txt': { build: () => buildText(regexLines()) },
  'ndjson_64k.ndjson': { build: () => buildText(ndjsonLines()) },
};


const sums=readFileSync('fixtures/SHA256SUMS','utf8').trim().split('\n');
for(const row of sums){
 const [digest,name]=row.trim().split(/\s+/);
 const data=FIXTURES[name].build();
 assert.equal(sha256(data),digest,name);
 writeFileSync('fixtures/'+name,data);console.log(name,data.length,digest);
}
