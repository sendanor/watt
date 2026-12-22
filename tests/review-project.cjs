'use strict';

const fs = require('node:fs');
const {join, resolve} = require('node:path');
const {tmpdir} = require('node:os');
const {execFileSync} = require('node:child_process');
const watt = resolve(process.env.WATT || 'target/debug/watt');

function project(t, files) {
    const dir = fs.mkdtempSync(join(tmpdir(), 'watt-review-qa-'));
    t.after(() => fs.rmSync(dir, {recursive: true, force: true}));
    for (const [file, text] of Object.entries(files)) fs.writeFileSync(join(dir, file), text);
    const cli = (...args) => execFileSync(watt, args, {cwd: dir, env: {}, encoding: 'utf8'});
    const read = file => fs.readFileSync(join(dir, file));
    function build(file) {
        cli('build', file, '-o', 'app.wasm');
        return new WebAssembly.Instance(new WebAssembly.Module(read('app.wasm'))).exports;
    }
    return {dir, cli, read, build};
}

module.exports = {project, watt};
