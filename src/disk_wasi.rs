//! WASI Preview 1 file operations for the compiler profile. Arguments and
//! proc_exit still use Wasmtime's adapter. No host directory is preopened.
use crate::{
    disk::{self, Disk},
    host::Command,
};
use std::io::{self, Read, Write};
use wasmtime::{Caller, Linker};

const WASI: &str = "wasi_snapshot_preview1";
const HOME: &[u8] = b"/home";
const READ: u64 = 2;
const WRITE: u64 = 64;
const CREATE: u32 = 1;
const EXCLUSIVE: u32 = 4;
const TRUNCATE: u32 = 8;

// errno values from the pinned Preview 1 typenames.witx.
type Wasi<T> = Result<T, u32>;
const BADF: u32 = 8;
const EXIST: u32 = 20;
const FAULT: u32 = 21;
const INVAL: u32 = 28;
const IO: u32 = 29;
const MFILE: u32 = 33;
const NOENT: u32 = 44;
const NOSPC: u32 = 51;
const NOTDIR: u32 = 54;
const NOTSUP: u32 = 58;
const NOTCAPABLE: u32 = 76;

struct Handle {
    name: String,
    offset: usize,
    rights: u64,
}

pub struct Mount {
    pub disk: Disk,
    pub(crate) git: bool,
    pub cwd: String,
    pub scratch: Option<Disk>,
    pub listing: Vec<String>,
    pub catalog: Option<io::Cursor<Vec<u8>>>,
    handles: Vec<Option<Handle>>,
    closed: [bool; 4],
    pub capture: Option<Vec<u8>>,
    pub diagnostics: Option<Vec<u8>>,
    output_left: usize,
}

impl Mount {
    pub fn new(disk: Disk) -> Self {
        Self {
            disk,
            git: false,
            cwd: String::new(),
            scratch: None,
            listing: Vec::new(),
            catalog: None,
            handles: (0..64).map(|_| None).collect(),
            closed: [false; 4],
            capture: None,
            diagnostics: None,
            output_left: 8 << 20,
        }
    }

    pub(crate) fn allow_record(&mut self, prompt_bytes: u32) {
        self.output_left = self
            .output_left
            .max((prompt_bytes as usize).saturating_add(22));
    }

    pub(crate) fn disconnect_input(&mut self) {
        self.closed[0] = true;
    }

    fn home(&self, fd: u32) -> Wasi<()> {
        if fd != 3 || self.closed[3] {
            Err(BADF)
        } else {
            Ok(())
        }
    }

    fn open(&mut self, name: &str, flags: u32, rights: u64) -> Wasi<u32> {
        // A catalog command can only create new files from the manifest.
        // Never allow it to read private files or truncate an existing path.
        if self.catalog.is_some()
            && (flags != (CREATE | EXCLUSIVE)
                || rights != WRITE
                || !self.listing.iter().any(|entry| entry == name))
        {
            return Err(NOTCAPABLE);
        }
        if !self.disk.accepts(name) {
            return Err(NOTCAPABLE);
        }
        if flags & !(CREATE | EXCLUSIVE | TRUNCATE) != 0 || rights & !(READ | WRITE) != 0 {
            return Err(NOTSUP);
        }
        if flags & (CREATE | TRUNCATE) != 0 && rights & WRITE == 0 {
            return Err(NOTCAPABLE);
        }
        if flags & EXCLUSIVE != 0 && flags & CREATE == 0 {
            return Err(INVAL);
        }
        let index = self.handles.iter().position(Option::is_none).ok_or(MFILE)?;
        if self.disk.conflicts(name) {
            return Err(NOTDIR);
        }
        let exists = self.disk.exists(name);
        if !exists && flags & CREATE == 0 {
            return Err(NOENT);
        }
        if exists && flags & EXCLUSIVE != 0 {
            return Err(EXIST);
        }
        if !exists || flags & TRUNCATE != 0 {
            self.disk.insert(name, Vec::new()).map_err(|_| NOSPC)?;
        }
        self.handles[index] = Some(Handle {
            name: name.into(),
            offset: 0,
            rights,
        });
        Ok(index as u32 + 4)
    }

    fn close(&mut self, fd: u32) -> Wasi<()> {
        if fd < 4 {
            if std::mem::replace(&mut self.closed[fd as usize], true) {
                return Err(BADF);
            }
        } else {
            self.handles
                .get_mut((fd - 4) as usize)
                .and_then(Option::take)
                .ok_or(BADF)?;
        }
        Ok(())
    }

    fn transfer(&mut self, fd: u32, right: u64, buf: &mut [u8]) -> Wasi<usize> {
        if fd < 4 {
            // Checkers never inherit a terminal or the parent shell's input.
            // A private compiler report opts into captured stdout. Other
            // checker invocations still expose only the diagnostic stream.
            if self.closed[fd as usize]
                || (self.diagnostics.is_some() && (fd == 0 || (fd == 1 && self.capture.is_none())))
            {
                return Err(BADF);
            }
            if right == WRITE && buf.len() > self.output_left {
                return Err(NOSPC);
            }
            let n = match (fd, right) {
                (0, READ) => match &mut self.catalog {
                    Some(input) => input.read(buf),
                    None => io::stdin().read(buf),
                },
                (1, WRITE) => match &mut self.capture {
                    Some(bytes) => bytes.write(buf),
                    None => crate::output::deliver(io::stdout().write(buf), buf.len()),
                },
                (2, WRITE) => match &mut self.diagnostics {
                    Some(bytes) => bytes.write(buf),
                    None => io::stderr().write(buf).or(Ok::<_, io::Error>(buf.len())),
                },
                _ => return Err(BADF),
            }
            .map_err(|_| IO)?;
            if right == WRITE {
                self.output_left -= n;
            }
            return Ok(n);
        }
        let h = self
            .handles
            .get_mut((fd - 4) as usize)
            .and_then(Option::as_mut)
            .ok_or(BADF)?;
        if h.rights & right == 0 {
            return Err(NOTCAPABLE);
        }
        let n = if right == WRITE {
            self.disk.write(&h.name, h.offset, buf).map_err(|_| NOSPC)?;
            buf.len()
        } else {
            self.disk.read_at(&h.name, h.offset, buf).map_err(|_| IO)?
        };
        h.offset += n;
        Ok(n)
    }
}

fn access(
    mut caller: Caller<'_, Command>,
    op: impl FnOnce(&mut Mount, &mut [u8]) -> Wasi<()>,
) -> u32 {
    let Some(memory) = caller.get_export("memory").and_then(|e| e.into_memory()) else {
        return FAULT;
    };
    let (bytes, state) = memory.data_and_store_mut(&mut caller);
    let Some(mount) = state.mount.as_mut() else {
        return BADF;
    };
    op(mount, bytes).err().unwrap_or(0)
}

fn region(mem: &mut [u8], ptr: u32, len: usize) -> Wasi<&mut [u8]> {
    mem.get_mut(ptr as usize..)
        .and_then(|tail| tail.get_mut(..len))
        .ok_or(FAULT)
}

fn transfer(
    caller: Caller<'_, Command>,
    right: u64,
    fd: u32,
    iov: u32,
    count: u32,
    out: u32,
) -> u32 {
    access(caller, |mount, mem| {
        // Check the result pointer before advancing a handle or changing data.
        region(mem, out, 4)?;
        if count > 1024 {
            return Err(INVAL);
        }
        let descriptors = region(mem, iov, count as usize * 8)?;
        let mut range = (0, 0);
        for entry in descriptors.as_chunks::<8>().0 {
            let ptr = u32::from_le_bytes(entry[..4].try_into().map_err(|_| FAULT)?);
            let len = u32::from_le_bytes(entry[4..].try_into().map_err(|_| FAULT)?);
            if len != 0 {
                // A short transfer is legal. Bound each host call and return
                // the exact byte count so the guest can resume at that offset.
                range = (ptr, len.min(65536));
                break;
            }
        }
        let n = mount.transfer(fd, right, region(mem, range.0, range.1 as usize)?)?;
        region(mem, out, 4)?.copy_from_slice(&(n as u32).to_le_bytes());
        Ok(())
    })
}

fn fd_prestat_get(caller: Caller<'_, Command>, fd: u32, out: u32) -> u32 {
    access(caller, |mount, mem| {
        mount.home(fd)?;
        let data = region(mem, out, 8)?;
        data.fill(0);
        data[4..].copy_from_slice(&(HOME.len() as u32).to_le_bytes());
        Ok(())
    })
}

fn fd_prestat_dir_name(caller: Caller<'_, Command>, fd: u32, ptr: u32, len: u32) -> u32 {
    access(caller, |mount, mem| {
        mount.home(fd)?;
        if (len as usize) < HOME.len() {
            return Err(INVAL);
        }
        region(mem, ptr, HOME.len())?.copy_from_slice(HOME);
        Ok(())
    })
}

// Preview 1 specifies this exact parameter list.
#[allow(clippy::too_many_arguments)]
fn path_open(
    caller: Caller<'_, Command>,
    fd: u32,
    lookup: u32,
    ptr: u32,
    len: u32,
    flags: u32,
    rights: u64,
    inherit: u64,
    options: u32,
    out: u32,
) -> u32 {
    access(caller, |mount, mem| {
        mount.home(fd)?;
        if lookup != 0 || inherit != 0 || options != 0 {
            return Err(NOTSUP);
        }
        if len as usize > disk::MAX_PATH {
            return Err(INVAL);
        }
        region(mem, out, 4)?;
        let name = std::str::from_utf8(region(mem, ptr, len as usize)?).map_err(|_| INVAL)?;
        let handle = mount.open(name, flags, rights)?;
        region(mem, out, 4)?.copy_from_slice(&handle.to_le_bytes());
        Ok(())
    })
}

pub fn install(linker: &mut Linker<Command>) -> anyhow::Result<()> {
    linker.allow_shadowing(true);
    linker.func_wrap(WASI, "fd_prestat_get", fd_prestat_get)?;
    linker.func_wrap(WASI, "fd_prestat_dir_name", fd_prestat_dir_name)?;
    linker.func_wrap(WASI, "path_open", path_open)?;
    for (name, right) in [("fd_read", READ), ("fd_write", WRITE)] {
        let handler =
            move |caller: Caller<'_, Command>, fd: u32, iov: u32, count: u32, out: u32| {
                transfer(caller, right, fd, iov, count, out)
            };
        linker.func_wrap(WASI, name, handler)?;
    }
    let close = |caller: Caller<'_, Command>, fd: u32| access(caller, |mount, _| mount.close(fd));
    linker.func_wrap(WASI, "fd_close", close)?;
    linker.allow_shadowing(false);
    Ok(())
}
