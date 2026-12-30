"""Assemble the six WATT tasks behind the ABI expected by Blood's published driver."""
from pathlib import Path
import re

base=Path('matched')
files={'csv_parse':'csv-blood','csv_count':'count-blood','regex_teddy':'search','json_ndjson':'json-blood','blake3':'blake3','sha256':'sha256'}
lines=['''(module
  ;; One live input at a time, as used by the upstream driver.
  (memory (export "memory") 160 160)
  (global $busy (mut i32) (i32.const 0))
  (func $alloc (export "bench_alloc") (param $size i32) (result i32)
    (if (i32.or (global.get $busy) (i32.gt_u (local.get $size) (i32.const 9437184)))
      (then (return (i32.const 0))))
    (global.set $busy (i32.const 1))
    (i32.const 1048576))
  (func $free (export "bench_free") (param $ptr i32) (param $size i32)
    (if (i32.eq (local.get $ptr) (i32.const 1048576))
      (then (global.set $busy (i32.const 0)))))''']
for task,folder in files.items():
    text=(base/folder/'program.watt').read_text().strip()
    assert text.startswith('(module') and text.endswith(')')
    text=text[len('(module'):-1]
    # The standalone programs share scratch addresses. Keep disjoint copies of their
    # input-independent data and restore only the needed constants once per batch.
    constants=[]
    lines.append('  ;; '+folder+'/program.watt')
    for line in text.splitlines():
        stripped=line.strip()
        if stripped.startswith(('(memory (export','(test ',';;')):continue
        if stripped.startswith('(data '):
            m=re.fullmatch(r'\(data \(i32.const (\d+)\) ("[^"]*")\)',stripped)
            assert m,line
            addr=int(m[1])
            if task=='regex_teddy':
                assert addr<512
                constants.append((addr+524288,m[2]))
            if task in ('blake3','sha256') and addr==64:
                constants.append((525312 if task=='blake3' else 525344,m[2]))
            continue
        line=re.sub(r' \(export "(?:scan|strict_fast|run|bench)"\)','',line)
        line=line.replace('$','$'+task+'_')
        lines.append(line)
    assert len(constants)==(16 if task=='regex_teddy' else 1 if task in ('sha256','blake3') else 0)
    for address,literal in constants:
        lines.append(f'  (data (i32.const {address}) {literal})')
    lines.append(f'  (func $entry_{task} (export "b_bench_{task}") (param i32 i32 i32 i32) (result i64)')
    if task=='regex_teddy':lines.append('    (memory.copy (i32.const 0) (i32.const 524288) (i32.const 512))')
    if task in ('blake3','sha256'):
        lines.append(f'    (memory.copy (i32.const 64) (i32.const {constants[0][0]}) (i32.const 32))')
    lines.append('    (call $'+task+'_bench_drive (local.get 0) (local.get 1) (local.get 2) (local.get 3)))')
lines.append(')')
path=base/'upstream'/'combined.watt'
path.parent.mkdir(exist_ok=True)
path.write_text('\n'.join(lines)+'\n')

src=path.read_text()
a=src.index('      local.get $blake3_v0 local.get $blake3_v4 i32x4.add')
b=src.index('      local.get $blake3_v0 local.get $blake3_v8 v128.xor local.set',a)
lines=src[a:b].replace('$blake3_','$').splitlines()
assert len(lines)==7*64
perm=[int(j) for j in re.findall(r'local.get \$m(\d+) ', '\n'.join(lines))]
p=perm[16:32]
q=list(range(16))
for i in range(7):
    assert q==perm[16*i:16*i+16]
    q=[q[k] for k in p]
def interleave(lines,width):
    """Issue a single operation from each of width independent mixing chains."""
    output=[]
    for j in range(0,len(lines),width*8):
        for h in range(8):
            for col in range(width):
                i=j+8*col+h
                l=lines[i].strip()
                if h%4:
                    l='local.get '+lines[i-1].split()[-1]+' '+l
                l=l.replace('local.tee $v','local.set $v')
                output.append('      '+l)
    return output
def make(name):
    width=4 if 'four' in name else 2 if 'two' in name else 1
    r=interleave(lines,width)
    pre,post=src[:a],src[b:]
    if 'compact' in name:
        pre=pre.replace('    (local $blake3_step i32)','    (local $blake3_round i32)\n    (local $blake3_step i32)')
        r=['      i32.const 7 local.set $round','      (loop $rounds']+r[:64]+[
         '      local.get $round i32.const 1 i32.sub local.tee $round',
         '      (if (then',
         '        '+' '.join(f'local.get $m{k}' for k in p),
         '        '+' '.join(f'local.set $m{k}' for k in reversed(range(16))),
         '        br $rounds)))']
    return pre+('\n'.join(r)+'\n').replace('$','$blake3_')+post

for name in ['four','compactfour','linear']:
    path.with_name(name+'.watt').write_text(make(name))
