//! Throwaway spike for issue #1: serve a small in-memory filesystem over loopback NFSv3 with
//! `nfsserve`, so it can be mounted with `mount_nfs` and poked at from Finder and the terminal.
//!
//! Every VFS call is logged to stderr as one line, so the macOS metadata traffic (`._*`,
//! `.DS_Store`) can be recorded. Replies can be delayed per operation by writing lines like
//! `write 2000` or `* 6000` (operation, milliseconds) to the control file, which is re-read on
//! every call. An empty or missing file means no delay. A `writerate <bytes/s>` line releases
//! WRITE replies one after another at that rate instead.
//!
//! Usage: nfs-mount-spike [port] [control-file]

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use nfsserve::nfs::{
    FSF_CANSETTIME, FSF_HOMOGENEOUS, FSF_SYMLINK, fattr3, fileid3, filename3, fsinfo3, ftype3,
    nfspath3, nfsstat3, nfstime3, post_op_attr, sattr3, set_atime, set_gid3, set_mode3, set_mtime,
    set_size3, set_uid3, specdata3,
};
use nfsserve::tcp::{NFSTcp, NFSTcpListener};
use nfsserve::vfs::{DirEntry, NFSFileSystem, ReadDirResult, VFSCapabilities};

const ROOT: fileid3 = 1;

enum Content {
    File(Vec<u8>),
    Dir(BTreeMap<Vec<u8>, fileid3>),
    Symlink(Vec<u8>),
}

struct Node {
    parent: fileid3,
    content: Content,
    mode: u32,
    uid: u32,
    gid: u32,
    atime: nfstime3,
    mtime: nfstime3,
    ctime: nfstime3,
}

struct State {
    nodes: HashMap<fileid3, Node>,
    next_id: fileid3,
}

struct MemFs {
    state: Mutex<State>,
    control: PathBuf,
    started: Instant,
    write_release: Mutex<Instant>,
    uid: u32,
    gid: u32,
}

fn now() -> nfstime3 {
    let d = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    nfstime3 { seconds: d.as_secs() as u32, nseconds: d.subsec_nanos() }
}

/// Local wall-clock time as HH:MM:SS.mmm, to line server events up with the macOS unified log.
fn wall_clock() -> String {
    let d = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let secs = d.as_secs() as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&secs, &mut tm) };
    format!("{:02}:{:02}:{:02}.{:03}", tm.tm_hour, tm.tm_min, tm.tm_sec, d.subsec_millis())
}

fn name(n: &[u8]) -> String {
    String::from_utf8_lossy(n).into_owned()
}

impl MemFs {
    fn new(control: PathBuf) -> Self {
        let uid = unsafe { libc::getuid() };
        let gid = unsafe { libc::getgid() };
        let fs = MemFs {
            state: Mutex::new(State { nodes: HashMap::new(), next_id: ROOT + 1 }),
            control,
            started: Instant::now(),
            write_release: Mutex::new(Instant::now()),
            uid,
            gid,
        };
        {
            let mut s = fs.state.lock().unwrap();
            let t = now();
            s.nodes.insert(
                ROOT,
                Node { parent: ROOT, content: Content::Dir(BTreeMap::new()), mode: 0o755, uid, gid, atime: t, mtime: t, ctime: t },
            );
        }
        // Seed a couple of files so there is something to list and open straight away.
        fs.seed(ROOT, b"hello.txt", b"Hello from the proofs NFS spike.\n".to_vec());
        let docs = fs.seed_dir(ROOT, b"docs");
        fs.seed(docs, b"notes.txt", b"Some notes.\n".to_vec());
        fs
    }

    fn seed(&self, dir: fileid3, n: &[u8], data: Vec<u8>) {
        let mut s = self.state.lock().unwrap();
        self.insert(&mut s, dir, n, Content::File(data), 0o644);
    }

    fn seed_dir(&self, dir: fileid3, n: &[u8]) -> fileid3 {
        let mut s = self.state.lock().unwrap();
        self.insert(&mut s, dir, n, Content::Dir(BTreeMap::new()), 0o755)
    }

    fn insert(&self, s: &mut State, dir: fileid3, n: &[u8], content: Content, mode: u32) -> fileid3 {
        let id = s.next_id;
        s.next_id += 1;
        let t = now();
        s.nodes.insert(id, Node { parent: dir, content, mode, uid: self.uid, gid: self.gid, atime: t, mtime: t, ctime: t });
        let parent = s.nodes.get_mut(&dir).unwrap();
        if let Content::Dir(children) = &mut parent.content {
            children.insert(n.to_vec(), id);
        }
        parent.mtime = t;
        parent.ctime = t;
        id
    }

    fn attr(id: fileid3, node: &Node) -> fattr3 {
        let (ftype, size, nlink) = match &node.content {
            Content::File(d) => (ftype3::NF3REG, d.len() as u64, 1),
            Content::Dir(_) => (ftype3::NF3DIR, 4096, 2),
            Content::Symlink(t) => (ftype3::NF3LNK, t.len() as u64, 1),
        };
        fattr3 {
            ftype,
            mode: node.mode,
            nlink,
            uid: node.uid,
            gid: node.gid,
            size,
            used: size,
            rdev: specdata3::default(),
            fsid: 0x7072_6f6f_6673, // "proofs"
            fileid: id,
            atime: node.atime,
            mtime: node.mtime,
            ctime: node.ctime,
        }
    }

    fn log(&self, op: &str, detail: String) {
        let t = self.started.elapsed().as_secs_f64();
        eprintln!("[{t:9.3} {}] {op:<16} {detail}", wall_clock());
    }

    /// With a `writerate <bytes/s>` line in the control file, WRITE replies are released one
    /// after another at that rate, the way a full Pending buffer drains at the upload rate.
    async fn write_rate_limit(&self, len: usize) {
        let Ok(text) = std::fs::read_to_string(&self.control) else { return };
        let Some(rate) = text.lines().find_map(|l| l.strip_prefix("writerate ")?.trim().parse::<f64>().ok()) else {
            return;
        };
        let release = {
            let mut next = self.write_release.lock().unwrap();
            let start = (*next).max(Instant::now());
            *next = start + Duration::from_secs_f64(len as f64 / rate);
            *next
        };
        let waited = release.saturating_duration_since(Instant::now());
        tokio::time::sleep_until(release.into()).await;
        self.log("writerate", format!("len={len} held={}ms", waited.as_millis()));
    }

    /// Sleeps for the delay configured for `op` in the control file, if any.
    async fn delay(&self, op: &str) {
        let Ok(text) = std::fs::read_to_string(&self.control) else { return };
        for line in text.lines() {
            let mut parts = line.split_whitespace();
            let (Some(target), Some(ms)) = (parts.next(), parts.next()) else { continue };
            if target == "writerate" {
                continue;
            }
            if target == op || target == "*" {
                if let Ok(ms) = ms.parse::<u64>()
                    && ms > 0 {
                        self.log("delay", format!("{op} {ms}ms"));
                        tokio::time::sleep(Duration::from_millis(ms)).await;
                    }
                return;
            }
        }
    }

    fn apply_sattr(node: &mut Node, a: &sattr3) {
        if let set_mode3::mode(m) = a.mode {
            node.mode = m;
        }
        if let set_uid3::uid(u) = a.uid {
            node.uid = u;
        }
        if let set_gid3::gid(g) = a.gid {
            node.gid = g;
        }
        if let set_size3::size(sz) = a.size
            && let Content::File(d) = &mut node.content {
                d.resize(sz as usize, 0);
                node.mtime = now();
            }
        match a.atime {
            set_atime::SET_TO_CLIENT_TIME(t) => node.atime = t,
            set_atime::SET_TO_SERVER_TIME => node.atime = now(),
            set_atime::DONT_CHANGE => {}
        }
        match a.mtime {
            set_mtime::SET_TO_CLIENT_TIME(t) => node.mtime = t,
            set_mtime::SET_TO_SERVER_TIME => node.mtime = now(),
            set_mtime::DONT_CHANGE => {}
        }
        node.ctime = now();
    }

    fn create_node(&self, dirid: fileid3, n: &filename3, content: Content, mode: u32) -> Result<(fileid3, fattr3), nfsstat3> {
        let mut s = self.state.lock().unwrap();
        match s.nodes.get(&dirid).map(|d| &d.content) {
            Some(Content::Dir(children)) => {
                if children.contains_key(&n.0) {
                    return Err(nfsstat3::NFS3ERR_EXIST);
                }
            }
            Some(_) => return Err(nfsstat3::NFS3ERR_NOTDIR),
            None => return Err(nfsstat3::NFS3ERR_STALE),
        }
        let id = self.insert(&mut s, dirid, &n.0, content, mode);
        Ok((id, Self::attr(id, &s.nodes[&id])))
    }
}

#[async_trait]
impl NFSFileSystem for MemFs {
    fn capabilities(&self) -> VFSCapabilities {
        VFSCapabilities::ReadWrite
    }

    fn root_dir(&self) -> fileid3 {
        ROOT
    }

    async fn lookup(&self, dirid: fileid3, filename: &filename3) -> Result<fileid3, nfsstat3> {
        self.delay("lookup").await;
        let s = self.state.lock().unwrap();
        let dir = s.nodes.get(&dirid).ok_or(nfsstat3::NFS3ERR_STALE)?;
        let res = match (&dir.content, filename.0.as_slice()) {
            (Content::Dir(_), b".") => Ok(dirid),
            (Content::Dir(_), b"..") => Ok(dir.parent),
            (Content::Dir(c), n) => c.get(n).copied().ok_or(nfsstat3::NFS3ERR_NOENT),
            _ => Err(nfsstat3::NFS3ERR_NOTDIR),
        };
        self.log("lookup", format!("dir={dirid} name={:?} -> {res:?}", name(&filename.0)));
        res
    }

    async fn getattr(&self, id: fileid3) -> Result<fattr3, nfsstat3> {
        self.delay("getattr").await;
        let s = self.state.lock().unwrap();
        let res = s.nodes.get(&id).map(|n| Self::attr(id, n)).ok_or(nfsstat3::NFS3ERR_STALE);
        self.log("getattr", format!("id={id} ok={}", res.is_ok()));
        res
    }

    async fn setattr(&self, id: fileid3, setattr: sattr3) -> Result<fattr3, nfsstat3> {
        self.delay("setattr").await;
        let mut s = self.state.lock().unwrap();
        let node = s.nodes.get_mut(&id).ok_or(nfsstat3::NFS3ERR_STALE)?;
        Self::apply_sattr(node, &setattr);
        self.log("setattr", format!("id={id} {setattr:?}"));
        Ok(Self::attr(id, node))
    }

    async fn read(&self, id: fileid3, offset: u64, count: u32) -> Result<(Vec<u8>, bool), nfsstat3> {
        self.delay("read").await;
        let s = self.state.lock().unwrap();
        let node = s.nodes.get(&id).ok_or(nfsstat3::NFS3ERR_STALE)?;
        let Content::File(data) = &node.content else { return Err(nfsstat3::NFS3ERR_ISDIR) };
        let start = (offset as usize).min(data.len());
        let end = (start + count as usize).min(data.len());
        self.log("read", format!("id={id} off={offset} count={count} -> {}", end - start));
        Ok((data[start..end].to_vec(), end >= data.len()))
    }

    async fn write(&self, id: fileid3, offset: u64, data: &[u8]) -> Result<fattr3, nfsstat3> {
        self.delay("write").await;
        self.write_rate_limit(data.len()).await;
        let mut s = self.state.lock().unwrap();
        let node = s.nodes.get_mut(&id).ok_or(nfsstat3::NFS3ERR_STALE)?;
        let Content::File(buf) = &mut node.content else { return Err(nfsstat3::NFS3ERR_ISDIR) };
        let end = offset as usize + data.len();
        if buf.len() < end {
            buf.resize(end, 0);
        }
        buf[offset as usize..end].copy_from_slice(data);
        node.mtime = now();
        node.ctime = node.mtime;
        self.log("write", format!("id={id} off={offset} len={}", data.len()));
        Ok(Self::attr(id, node))
    }

    async fn create(&self, dirid: fileid3, filename: &filename3, attr: sattr3) -> Result<(fileid3, fattr3), nfsstat3> {
        self.delay("create").await;
        let mode = if let set_mode3::mode(m) = attr.mode { m } else { 0o644 };
        let res = match self.create_node(dirid, filename, Content::File(Vec::new()), mode) {
            Ok((id, _)) => {
                let mut s = self.state.lock().unwrap();
                let node = s.nodes.get_mut(&id).unwrap();
                Self::apply_sattr(node, &attr);
                Ok((id, Self::attr(id, node)))
            }
            Err(e) => Err(e),
        };
        self.log("create", format!("dir={dirid} name={:?} -> {:?}", name(&filename.0), res.as_ref().map(|r| r.0)));
        res
    }

    async fn create_exclusive(&self, dirid: fileid3, filename: &filename3) -> Result<fileid3, nfsstat3> {
        self.delay("create_exclusive").await;
        let res = self.create_node(dirid, filename, Content::File(Vec::new()), 0o644).map(|r| r.0);
        self.log("create_exclusive", format!("dir={dirid} name={:?} -> {res:?}", name(&filename.0)));
        res
    }

    async fn mkdir(&self, dirid: fileid3, dirname: &filename3) -> Result<(fileid3, fattr3), nfsstat3> {
        self.delay("mkdir").await;
        let res = self.create_node(dirid, dirname, Content::Dir(BTreeMap::new()), 0o755);
        self.log("mkdir", format!("dir={dirid} name={:?} -> {:?}", name(&dirname.0), res.as_ref().map(|r| r.0)));
        res
    }

    async fn remove(&self, dirid: fileid3, filename: &filename3) -> Result<(), nfsstat3> {
        self.delay("remove").await;
        let res = (|| {
            let mut s = self.state.lock().unwrap();
            let Some(Content::Dir(children)) = s.nodes.get(&dirid).map(|d| &d.content) else {
                return Err(nfsstat3::NFS3ERR_NOTDIR);
            };
            let id = *children.get(&filename.0).ok_or(nfsstat3::NFS3ERR_NOENT)?;
            if let Content::Dir(c) = &s.nodes[&id].content
                && !c.is_empty() {
                    return Err(nfsstat3::NFS3ERR_NOTEMPTY);
                }
            s.nodes.remove(&id);
            let dir = s.nodes.get_mut(&dirid).unwrap();
            if let Content::Dir(children) = &mut dir.content {
                children.remove(&filename.0);
            }
            dir.mtime = now();
            dir.ctime = dir.mtime;
            Ok(())
        })();
        self.log("remove", format!("dir={dirid} name={:?} -> {res:?}", name(&filename.0)));
        res
    }

    async fn rename(&self, from_dirid: fileid3, from_filename: &filename3, to_dirid: fileid3, to_filename: &filename3) -> Result<(), nfsstat3> {
        self.delay("rename").await;
        let res = (|| {
            let mut s = self.state.lock().unwrap();
            let lookup = |s: &State, dir: fileid3, n: &[u8]| match s.nodes.get(&dir).map(|d| &d.content) {
                Some(Content::Dir(c)) => Ok(c.get(n).copied()),
                Some(_) => Err(nfsstat3::NFS3ERR_NOTDIR),
                None => Err(nfsstat3::NFS3ERR_STALE),
            };
            let id = lookup(&s, from_dirid, &from_filename.0)?.ok_or(nfsstat3::NFS3ERR_NOENT)?;
            if let Some(existing) = lookup(&s, to_dirid, &to_filename.0)? {
                if existing == id {
                    return Ok(());
                }
                if let Content::Dir(c) = &s.nodes[&existing].content
                    && !c.is_empty() {
                        return Err(nfsstat3::NFS3ERR_NOTEMPTY);
                    }
                s.nodes.remove(&existing);
            }
            let t = now();
            for (dir, add) in [(from_dirid, false), (to_dirid, true)] {
                let d = s.nodes.get_mut(&dir).unwrap();
                if let Content::Dir(c) = &mut d.content {
                    if add {
                        c.insert(to_filename.0.clone(), id);
                    } else {
                        c.remove(&from_filename.0);
                    }
                }
                d.mtime = t;
                d.ctime = t;
            }
            let node = s.nodes.get_mut(&id).unwrap();
            node.parent = to_dirid;
            node.ctime = t;
            Ok(())
        })();
        self.log(
            "rename",
            format!("{from_dirid}/{:?} -> {to_dirid}/{:?} -> {res:?}", name(&from_filename.0), name(&to_filename.0)),
        );
        res
    }

    async fn readdir(&self, dirid: fileid3, start_after: fileid3, max_entries: usize) -> Result<ReadDirResult, nfsstat3> {
        self.delay("readdir").await;
        let s = self.state.lock().unwrap();
        let Some(Content::Dir(children)) = s.nodes.get(&dirid).map(|d| &d.content) else {
            return Err(nfsstat3::NFS3ERR_NOTDIR);
        };
        // Order by fileid, so `start_after` stays meaningful when entries are removed mid-listing.
        let mut all: Vec<(fileid3, &Vec<u8>)> = children.iter().map(|(n, id)| (*id, n)).collect();
        all.sort();
        let rest: Vec<_> = all.into_iter().filter(|(id, _)| *id > start_after).collect();
        let end = rest.len() <= max_entries;
        let entries = rest
            .into_iter()
            .take(max_entries)
            .map(|(id, n)| DirEntry { fileid: id, name: n.clone().into(), attr: Self::attr(id, &s.nodes[&id]) })
            .collect::<Vec<_>>();
        self.log("readdir", format!("dir={dirid} after={start_after} -> {} entries end={end}", entries.len()));
        Ok(ReadDirResult { entries, end })
    }

    /// nfsserve's default FSINFO advertises rtpref = 124 KiB, which caps the macOS client's read
    /// size below the `rwsize` mount option. SPIKE_RTPREF (bytes) overrides it.
    async fn fsinfo(&self, root_fileid: fileid3) -> Result<fsinfo3, nfsstat3> {
        let attr = self.getattr(root_fileid).await?;
        let rtpref = std::env::var("SPIKE_RTPREF").ok().and_then(|v| v.parse().ok()).unwrap_or(1024 * 124);
        self.log("fsinfo", format!("rtpref={rtpref}"));
        Ok(fsinfo3 {
            obj_attributes: post_op_attr::attributes(attr),
            rtmax: 1024 * 1024,
            rtpref,
            rtmult: 1024 * 1024,
            wtmax: 1024 * 1024,
            wtpref: 1024 * 1024,
            wtmult: 1024 * 1024,
            dtpref: 1024 * 1024,
            maxfilesize: 128 * 1024 * 1024 * 1024,
            time_delta: nfstime3 { seconds: 0, nseconds: 1_000_000 },
            properties: FSF_SYMLINK | FSF_HOMOGENEOUS | FSF_CANSETTIME,
        })
    }

    async fn symlink(&self, dirid: fileid3, linkname: &filename3, symlink: &nfspath3, _attr: &sattr3) -> Result<(fileid3, fattr3), nfsstat3> {
        self.delay("symlink").await;
        let res = self.create_node(dirid, linkname, Content::Symlink(symlink.0.clone()), 0o777);
        self.log("symlink", format!("dir={dirid} name={:?} -> {:?}", name(&linkname.0), res.as_ref().map(|r| r.0)));
        res
    }

    async fn readlink(&self, id: fileid3) -> Result<nfspath3, nfsstat3> {
        self.delay("readlink").await;
        let s = self.state.lock().unwrap();
        self.log("readlink", format!("id={id}"));
        match s.nodes.get(&id).map(|n| &n.content) {
            Some(Content::Symlink(t)) => Ok(t.clone().into()),
            Some(_) => Err(nfsstat3::NFS3ERR_INVAL),
            None => Err(nfsstat3::NFS3ERR_STALE),
        }
    }
}

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "nfsserve=warn".into()))
        .with_writer(std::io::stderr)
        .init();
    let mut args = std::env::args().skip(1);
    let port: u16 = args.next().map(|p| p.parse().expect("port must be a number")).unwrap_or(11111);
    let control = PathBuf::from(args.next().unwrap_or_else(|| "/tmp/nfs-spike-delay".into()));
    // Bind to loopback only: nothing off this Mac can reach the server, and the macOS
    // application firewall does not prompt for loopback listeners.
    let listener = NFSTcpListener::bind(&format!("127.0.0.1:{port}"), MemFs::new(control.clone()))
        .await
        .expect("bind");
    eprintln!("listening on 127.0.0.1:{port}, delay control file {}", control.display());
    listener.handle_forever().await.expect("serve");
}
