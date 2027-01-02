//! Where the user wants a file. By the time it is there, another program can
//! have moved the folder, or written a file of that name.

use anyhow::{Context, Result, anyhow, bail, ensure};
use sha2::{Digest, Sha256};
use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io::{self, ErrorKind, Read},
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
    time::SystemTime,
};
use uuid::Uuid;

/// Names in the private folder: the new file, and the one that it replaces.
const NEW: &str = "new";
const OLD: &str = "old";
const CHANGED: &str = "选好位置后，同名文件有变化，没有覆盖";

/// How a file can get a name that is in use. What the disk does at once, no
/// other program can come between.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Way {
    /// Two files exchange their names.
    Swap,
    /// The old file leaves. The new one only gets the name if it is free.
    Move,
    /// A name is only sure to be free for a file that is made there.
    Create,
}

pub struct Place {
    path: PathBuf,
    folder: Folder,
    name: OsString,
    /// The file that the user agreed to replace.
    before: Option<State>,
}
impl Place {
    /// Hold on to the folder as soon as it is chosen.
    pub fn choose(path: PathBuf) -> Result<Self> {
        let (Some(folder), Some(name)) = (path.parent(), path.file_name()) else {
            bail!("没有选择文件");
        };
        let (folder, name) = (Folder::open(folder)?, name.to_owned());
        let before = state(&folder, &name).context("无法读取同名的文件，请换一个名称")?;
        Ok(Self {
            path,
            folder,
            name,
            before,
        })
    }
    /// Save all that can be read. Returns where it is, which is next to the
    /// chosen place if the file there cannot be replaced safely.
    pub fn save(&self, from: &mut impl Read) -> Result<PathBuf> {
        // An interrupted download must not look like a complete archive. Others
        // may use the folder as well, so the file is in a new one of its own
        // until it gets its name.
        let hidden = format!(".dsh-export-{}", Uuid::new_v4());
        let saved = self.save_in(&hidden, from);
        match (saved, self.folder.remove_folder(&hidden)) {
            (Err(e), Err(full)) if full.kind() == ErrorKind::DirectoryNotEmpty => {
                bail!("{e}。文件夹「{hidden}」里还有其他文件")
            }
            (saved, _) => saved,
        }
    }
    fn save_in(&self, hidden: &str, from: &mut impl Read) -> Result<PathBuf> {
        let stage = self.folder.private(hidden)?;
        let mut new = stage.create(NEW)?;
        let saved = self.save_from(&stage, &mut new, from);
        // Nothing else in there is ours.
        if matches!(stage.holds(NEW, &new), Ok(Some(true))) {
            let _ = stage.remove(NEW);
        }
        saved
    }
    fn save_from(&self, stage: &Folder, new: &mut File, from: &mut impl Read) -> Result<PathBuf> {
        ensure!(stage.is_private(new)?, "无法在所选文件夹里新建私有的文件夹");
        io::copy(from, new)?;
        new.sync_all()?;
        let folder = self.path.parent();
        ensure!(
            folder.is_some_and(|path| self.folder.is_at(path)),
            "所选文件夹已被移动或替换"
        );
        // Of two exports that replace one file, the second has to see that the
        // first one did.
        static NAMING: Mutex<()> = Mutex::new(());
        let _naming = NAMING.lock().unwrap_or_else(PoisonError::into_inner);
        let now = state(&self.folder, &self.name).context(CHANGED)?;
        // Not every disk knows who may use a folder.
        ensure!(
            stage.holds(NEW, new)? == Some(true),
            "导出的文件已被移动或替换"
        );
        if now.is_none() {
            // The file that was agreed on can also be gone.
            stage.give(NEW, &self.folder, &self.name).map_err(changed)?;
            return Ok(self.path.clone());
        }
        ensure!(now == self.before, CHANGED);
        self.replace(stage, stage.way()?, new)
    }
    fn replace(&self, stage: &Folder, way: Way, new: &File) -> Result<PathBuf> {
        if way == Way::Create {
            let name = self.give(stage, NEW)?;
            return Ok(self.path.with_file_name(name));
        }
        let traded = self.trade(stage, way, NEW, OLD);
        self.settle(stage, way, new, traded)?;
        Ok(self.path.clone())
    }
    /// The file `new` gets the name, and the one that had it becomes `old`.
    fn trade(&self, stage: &Folder, way: Way, new: &str, old: &str) -> io::Result<()> {
        if way == Way::Swap {
            stage.swap(new, &self.folder, &self.name)?;
            return stage.rename(new, stage, old);
        }
        self.folder.rename(&self.name, stage, old)?;
        stage.give(new, &self.folder, &self.name)
    }
    /// The old file can be another one than a moment ago. In the private folder
    /// it stays the same, so this is the time to see whether it may go.
    fn settle(&self, stage: &Folder, way: Way, new: &File, traded: io::Result<()>) -> Result<()> {
        // Windows numbers a file on a FAT disk anew when it changes the folder.
        let known = |file: Option<State>| file.map(|(known, _)| known);
        let problem = match traded {
            Ok(()) if matches!(state(stage, OLD), Ok(old) if known(old) == known(self.before)) => {
                let _ = stage.remove(OLD);
                return Ok(());
            }
            Ok(()) => {
                let _ = self.trade(stage, way, OLD, NEW);
                anyhow!(CHANGED)
            }
            Err(e) => changed(e),
        };
        // Somebody else can have been faster again. Then both files stay.
        for file in [OLD, NEW] {
            if stage.holds(file, new)? == Some(false) {
                let name = self.give(stage, file)?;
                if name != self.name {
                    let name = name.to_string_lossy();
                    bail!("{problem}。一个同名文件已改名为「{name}」");
                }
            }
        }
        Err(problem)
    }
    /// The file gets the chosen name, or the first one like it that is free.
    fn give(&self, stage: &Folder, file: &str) -> Result<OsString> {
        let (chosen, mut name) = (Path::new(&self.name), self.name.clone());
        for number in 2.. {
            match stage.give(file, &self.folder, &name) {
                Err(e) if e.kind() == ErrorKind::AlreadyExists => (),
                given => return Ok(given.map(|()| name)?),
            }
            name = chosen.file_stem().unwrap_or_default().to_owned();
            name.push(format!(" {number}"));
            if let Some(kind) = chosen.extension() {
                name.push(".");
                name.push(kind);
            }
        }
        bail!(CHANGED)
    }
}
/// That a name is taken or gone by now is no fault of the system.
fn changed(e: io::Error) -> anyhow::Error {
    match e.kind() {
        ErrorKind::AlreadyExists | ErrorKind::NotFound => anyhow!(CHANGED),
        _ => e.into(),
    }
}
/// What tells a file from the next one of its name: the size, the last change,
/// when it was made, what is in it, and its number. A number can be used again,
/// and the times can be set.
type State = ((u64, SystemTime, Option<SystemTime>, [u8; 32]), u64);
fn state(folder: &Folder, name: impl AsRef<OsStr>) -> Result<Option<State>> {
    let mut file = match folder.read(name.as_ref()) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        file => file?,
    };
    let known = file.metadata()?;
    ensure!(known.is_file(), "不是一个文件");
    let (mut text, mut part) = (Sha256::new(), vec![0; 1 << 16]);
    loop {
        match file.read(&mut part)? {
            0 => break,
            length => text.update(&part[..length]),
        }
    }
    let (made, number) = (known.created().ok(), number(&file)?.1);
    let text = text.finalize().into();
    let known = (known.len(), known.modified()?, made, text);
    Ok(Some((known, number)))
}

/// A folder that stays the same one, whatever happens to its path.
#[cfg(unix)]
use unix::{Folder, number};
#[cfg(unix)]
mod unix {
    use super::Way;
    use rustix::{
        fs::{
            AtFlags, Mode, OFlags, RenameFlags, mkdirat, open, openat, renameat, renameat_with,
            statat, unlinkat,
        },
        io::Errno,
    };
    use std::{
        ffi::OsStr,
        fs::File,
        io::{self, Read},
        os::unix::fs::MetadataExt,
        path::Path,
    };

    /// The disk and the number of a file.
    pub fn number(file: &File) -> io::Result<(u64, u64)> {
        let file = file.metadata()?;
        Ok((file.dev(), file.ino()))
    }
    pub struct Folder(File);
    impl Folder {
        pub fn open(path: &Path) -> io::Result<Self> {
            // Not everybody who may put a file there may list the others.
            #[cfg(target_os = "macos")]
            let unlisted = OFlags::from_bits_retain(0x4000_0000); // O_EXEC
            #[cfg(not(target_os = "macos"))]
            let unlisted = OFlags::PATH;
            let open = |how| {
                open(
                    path,
                    how | OFlags::DIRECTORY | OFlags::CLOEXEC,
                    Mode::empty(),
                )
            };
            let folder = open(OFlags::RDONLY).or_else(|_| open(unlisted))?;
            Ok(Self(folder.into()))
        }
        pub fn is_at(&self, path: &Path) -> bool {
            let (Ok(this), Ok(there)) = (self.0.metadata(), path.metadata()) else {
                return false;
            };
            (this.dev(), this.ino()) == (there.dev(), there.ino())
        }
        /// A new folder in this one that nobody else can use.
        pub fn private(&self, name: &str) -> io::Result<Self> {
            mkdirat(&self.0, name, Mode::RWXU)?;
            let how = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
            Ok(Self(openat(&self.0, name, how, Mode::empty())?.into()))
        }
        /// Whoever may rename the new folder can put another one there. Ours
        /// has the owner of a file that was made in it just now. A disk that
        /// does not know who may use something says the same of both.
        pub fn is_private(&self, file: &File) -> io::Result<bool> {
            let (folder, file) = (self.0.metadata()?, file.metadata()?);
            let open = |mode: u32| mode & 0o077 != 0;
            Ok(folder.uid() == file.uid() && (!open(folder.mode()) || open(file.mode())))
        }
        /// A new file that nobody else can read, like the session that it is
        /// for.
        pub fn create(&self, name: impl AsRef<OsStr>) -> io::Result<File> {
            let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC;
            Ok(openat(&self.0, name.as_ref(), flags, Mode::RUSR | Mode::WUSR)?.into())
        }
        /// Opens a file, but no link, and does not wait for a pipe.
        pub fn read(&self, name: &OsStr) -> io::Result<File> {
            let how = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
            Ok(openat(&self.0, name, how, Mode::empty())?.into())
        }
        /// Whether the name is that of an open file. `None` if it is free.
        pub fn holds(&self, name: &str, file: &File) -> io::Result<Option<bool>> {
            let there = match statat(&self.0, name, AtFlags::SYMLINK_NOFOLLOW) {
                Err(Errno::NOENT) => return Ok(None),
                there => there?,
            };
            // The types differ between systems.
            #[allow(clippy::unnecessary_cast)]
            let there = (there.st_dev as u64, there.st_ino as u64);
            Ok(Some(number(file)? == there))
        }
        /// What works on this disk, found out with two empty files.
        pub fn way(&self) -> io::Result<Way> {
            let (one, two) = ("one", "two");
            let made = (self.create(one), self.create(two));
            let rename = |from, to, how| renameat_with(&self.0, from, &self.0, to, how).is_ok();
            // On a FAT disk, macOS says so as well, but one of them is gone.
            let swaps = rename(one, two, RenameFlags::EXCHANGE) && self.remove(one).is_ok();
            let _ = self.remove(one);
            let moves = rename(two, one, RenameFlags::NOREPLACE);
            let _ = (self.remove(one), self.remove(two));
            let _ = (made.0?, made.1?);
            Ok(match (swaps, moves) {
                (true, _) => Way::Swap,
                (_, true) => Way::Move,
                _ => Way::Create,
            })
        }
        /// A file here and one in another folder exchange their names.
        pub fn swap(&self, one: &str, folder: &Self, other: &OsStr) -> io::Result<()> {
            let how = RenameFlags::EXCHANGE;
            Ok(renameat_with(&self.0, one, &folder.0, other, how)?)
        }
        /// Replaces the file that has the name.
        pub fn rename(&self, from: impl AsRef<OsStr>, folder: &Self, to: &str) -> io::Result<()> {
            Ok(renameat(&self.0, from.as_ref(), &folder.0, to)?)
        }
        /// Fails if there is a file of that name.
        pub fn give(&self, from: &str, folder: &Self, to: &OsStr) -> io::Result<()> {
            match renameat_with(&self.0, from, &folder.0, to, RenameFlags::NOREPLACE) {
                // Not every disk can do that.
                Err(Errno::NOTSUP | Errno::INVAL | Errno::NOSYS) => {
                    folder.fill(to, &mut self.read(from.as_ref())?)
                }
                done => Ok(done?),
            }
        }
        /// Writes a new file. That is the same one, whatever gets its name.
        pub fn fill(&self, name: &OsStr, from: &mut impl Read) -> io::Result<()> {
            let mut file = self.create(name)?;
            let filled = io::copy(from, &mut file).and_then(|_| file.sync_all());
            if filled.is_err() {
                // A part of it must not look like an archive.
                let _ = file.set_len(0);
            }
            filled
        }
        pub fn remove(&self, name: &str) -> io::Result<()> {
            Ok(unlinkat(&self.0, name, AtFlags::empty())?)
        }
        /// Fails if something is in it.
        pub fn remove_folder(&self, name: &str) -> io::Result<()> {
            Ok(unlinkat(&self.0, name, AtFlags::REMOVEDIR)?)
        }
    }
}
/// Windows has no names relative to a folder, but lets nobody move a folder
/// that is open without FILE_SHARE_DELETE.
#[cfg(windows)]
use windows::{Folder, number};
#[cfg(windows)]
mod windows {
    use super::Way;
    use std::{
        ffi::OsStr,
        fs::{self, File, OpenOptions},
        io::{self, ErrorKind},
        os::windows::fs::OpenOptionsExt,
        path::{Path, PathBuf},
    };

    /// The disk and the number of a file.
    pub fn number(file: &File) -> io::Result<(u64, u64)> {
        let file = winapi_util::file::information(file)?;
        Ok((file.volume_serial_number(), file.file_index()))
    }
    pub struct Folder {
        path: PathBuf,
        _open: File,
    }
    impl Folder {
        pub fn open(path: &Path) -> io::Result<Self> {
            // Past every link, because those can still be changed.
            let path = path.canonicalize()?;
            let open = OpenOptions::new()
                .read(true)
                .share_mode(3) // FILE_SHARE_READ | FILE_SHARE_WRITE
                .custom_flags(0x0200_0000) // FILE_FLAG_BACKUP_SEMANTICS
                .open(&path)?;
            Ok(Self { path, _open: open })
        }
        pub fn is_at(&self, path: &Path) -> bool {
            path.canonicalize().is_ok_and(|path| path == self.path)
        }
        /// A new folder in this one, for the same people.
        pub fn private(&self, name: &str) -> io::Result<Self> {
            let path = self.path.join(name);
            fs::create_dir(&path)?;
            Self::open(&path)
        }
        pub fn is_private(&self, _: &File) -> io::Result<bool> {
            Ok(true)
        }
        pub fn create(&self, name: &str) -> io::Result<File> {
            File::create_new(self.path.join(name))
        }
        /// Opens a file, but no link, and none that somebody writes to.
        pub fn read(&self, name: &OsStr) -> io::Result<File> {
            OpenOptions::new()
                .read(true)
                .share_mode(5) // FILE_SHARE_READ | FILE_SHARE_DELETE
                // FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT
                .custom_flags(0x0220_0000)
                .open(self.path.join(name))
        }
        /// Whether the name is that of an open file. `None` if it is free.
        pub fn holds(&self, name: &str, file: &File) -> io::Result<Option<bool>> {
            // Like this, it does not have to be readable.
            let there = OpenOptions::new()
                .access_mode(0)
                .custom_flags(0x0220_0000)
                .open(self.path.join(name));
            match there {
                Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
                there => Ok(Some(number(&there?)? == number(file)?)),
            }
        }
        pub fn way(&self) -> io::Result<Way> {
            Ok(Way::Move)
        }
        pub fn swap(&self, _: &str, _: &Self, _: &OsStr) -> io::Result<()> {
            Err(ErrorKind::Unsupported.into())
        }
        pub fn rename(&self, from: impl AsRef<OsStr>, folder: &Self, to: &str) -> io::Result<()> {
            fs::rename(self.path.join(from.as_ref()), folder.path.join(to))
        }
        /// Fails if there is a file of that name.
        pub fn give(&self, from: &str, folder: &Self, to: &OsStr) -> io::Result<()> {
            let mut from = tempfile::TempPath::try_from_path(self.path.join(from))?;
            from.disable_cleanup(true);
            Ok(from.persist_noclobber(folder.path.join(to))?)
        }
        pub fn remove(&self, name: &str) -> io::Result<()> {
            fs::remove_file(self.path.join(name))
        }
        /// Fails if something is in it.
        pub fn remove_folder(&self, name: &str) -> io::Result<()> {
            fs::remove_dir(self.path.join(name))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(target_os = "macos")]
    use std::os::macos::fs::FileTimesExt;
    #[cfg(windows)]
    use std::os::windows::fs::FileTimesExt;
    use std::{fs, io::Write, sync::Barrier, thread, time::Duration};

    /// A log that takes a while. Until it is there, others go on.
    struct Log<'a>(&'static [u8], &'a dyn Fn());
    impl Read for Log<'_> {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            if self.0.is_empty() {
                (self.1)();
            }
            self.0.read(buffer)
        }
    }
    /// Save while others do something, at the start or at the end.
    fn save(place: &Place, early: bool, others: &dyn Fn()) -> Result<PathBuf> {
        if early {
            others();
            return place.save(&mut Log(b"log", &|| {}));
        }
        place.save(&mut Log(b"log", others))
    }
    /// Files by name, at every depth.
    fn files(folder: &Path) -> Vec<(String, String)> {
        let mut all = Vec::new();
        for file in fs::read_dir(folder).unwrap().flatten() {
            let name = file.file_name().into_string().unwrap();
            if file.path().is_dir() {
                let inner = files(&file.path()).into_iter();
                all.extend(inner.map(|(file, text)| (format!("{name}/{file}"), text)));
            } else {
                all.push((name, fs::read_to_string(file.path()).unwrap()));
            }
        }
        all.sort();
        all
    }
    /// What [`files`] finds when these are there, and nothing else.
    fn only(files: &[(&str, &str)]) -> Vec<(String, String)> {
        let all = files.iter();
        all.map(|(name, text)| ((*name).into(), (*text).into()))
            .collect()
    }
    fn with_folder(test: impl FnOnce(&Path)) {
        let folder = std::env::temp_dir().join(format!("dsh-test-{}", Uuid::new_v4()));
        fs::create_dir(&folder).unwrap();
        test(&folder);
        fs::remove_dir_all(folder).unwrap();
    }
    /// Put another file there, like most programs that save something.
    fn put(file: &Path, text: &str) {
        let new = file.with_extension("another");
        fs::write(&new, text).unwrap();
        fs::rename(new, file).unwrap();
    }

    /// Another folder at the same path is not the one that the user saw.
    #[test]
    fn a_file_goes_only_into_the_chosen_folder() {
        for (early, replaced) in [(false, false), (false, true), (true, false), (true, true)] {
            with_folder(|folder| {
                let (chosen, moved) = (folder.join("chosen"), folder.join("moved"));
                fs::create_dir(&chosen).unwrap();
                let place = Place::choose(chosen.join("log.zip")).unwrap();
                let saved = save(&place, early, &|| {
                    if fs::rename(&chosen, &moved).is_ok() && replaced {
                        fs::create_dir(&chosen).unwrap();
                    }
                });
                // Windows does not let it move.
                if moved.exists() {
                    assert!(saved.unwrap_err().to_string().contains("文件夹"));
                    assert_eq!(files(folder), only(&[]));
                } else {
                    assert_eq!(saved.unwrap(), chosen.join("log.zip"));
                    assert_eq!(files(folder), only(&[("chosen/log.zip", "log")]));
                }
            });
        }
    }
    /// The user agreed to lose the file that was there, and no other.
    #[test]
    fn a_file_replaces_only_what_it_was_chosen_to_replace() {
        let open = |file: &Path| fs::File::options().write(true).open(file).unwrap();
        let time = |file: &Path| fs::metadata(file).unwrap().modified().unwrap();
        let set = |file: &Path, time| open(file).set_modified(time).unwrap();
        // The time, the size or the text tells.
        let later = |file: &Path| set(file, SystemTime::now() + Duration::from_secs(60));
        let write = |file: &Path| fs::write(file, "another").unwrap();
        let longer = |file: &Path| {
            let before = time(file);
            write(file);
            set(file, before);
        };
        let edit = |file: &Path| {
            let before = time(file);
            fs::write(file, "new").unwrap();
            set(file, before);
        };
        // A copy can have all but the number.
        let replace = |file: &Path| {
            let (new, old) = (file.with_extension("new"), fs::metadata(file).unwrap());
            fs::write(&new, "old").unwrap();
            let times = fs::FileTimes::new().set_modified(old.modified().unwrap());
            #[cfg(not(target_os = "linux"))]
            let times = times.set_created(old.created().unwrap());
            open(&new).set_times(times).unwrap();
            fs::rename(new, file).unwrap();
        };
        // The same file, which was made at another time.
        #[cfg(not(target_os = "linux"))]
        let made = |file: &Path| {
            let old = fs::metadata(file).unwrap();
            let made = old.created().unwrap() - Duration::from_secs(60);
            let times = fs::FileTimes::new().set_modified(old.modified().unwrap());
            open(file).set_times(times.set_created(made)).unwrap();
        };
        // Nobody can change that there.
        #[cfg(target_os = "linux")]
        let made = later;
        let remove = |file: &Path| fs::remove_file(file).unwrap();
        // The next file can get the number. Some clocks are not exact.
        let again = |file: &Path| {
            let before = time(file);
            remove(file);
            thread::sleep(Duration::from_millis(20));
            fs::write(file, "old").unwrap();
            set(file, before);
        };
        let others: [&dyn Fn(&Path); 9] = [
            &|_| {},
            &remove,
            &write,
            &longer,
            &edit,
            &later,
            &replace,
            &again,
            &made,
        ];
        for (before, others, kept) in [
            (None, others[0], None),
            (Some("old"), others[0], None),
            (Some("old"), others[1], None),
            (None, others[2], Some("another")),
            (Some("old"), others[3], Some("another")),
            (Some("old"), others[4], Some("new")),
            (Some("old"), others[5], Some("old")),
            (Some("old"), others[6], Some("old")),
            (Some("old"), others[7], Some("old")),
            (Some("old"), others[8], Some("old")),
        ] {
            with_folder(|folder| {
                let file = folder.join("log.zip");
                if let Some(text) = before {
                    fs::write(&file, text).unwrap();
                }
                let place = Place::choose(file.clone()).unwrap();
                // Even to move it for a moment would change this time.
                #[cfg(unix)]
                let touched = || {
                    use std::os::unix::fs::MetadataExt;
                    let file = fs::metadata(&file).unwrap();
                    (file.ctime(), file.ctime_nsec())
                };
                #[cfg(not(unix))]
                let touched = || fs::metadata(&file).unwrap().modified().unwrap();
                let before = std::cell::Cell::new(None);
                let saved = save(&place, false, &|| {
                    others(&file);
                    before.set(kept.map(|_| touched()));
                });
                if kept.is_some() {
                    assert!(saved.unwrap_err().to_string().contains("没有覆盖"));
                    assert_eq!(Some(touched()), before.get());
                } else {
                    assert_eq!(saved.unwrap(), file);
                }
                let text = kept.unwrap_or("log");
                assert_eq!(files(folder), only(&[("log.zip", text)]));
            });
        }
    }
    /// Each of them has found the place as it was chosen.
    #[test]
    fn one_of_several_exports_at_once_gets_the_name() {
        const LOGS: [&[u8]; 8] = [b"0", b"1", b"2", b"3", b"4", b"5", b"6", b"7"];
        for (round, before) in [None, Some("old")].into_iter().cycle().take(24).enumerate() {
            with_folder(|folder| {
                let file = folder.join("log.zip");
                if let Some(text) = before {
                    fs::write(&file, text).unwrap();
                }
                let places = LOGS.map(|_| Place::choose(file.clone()).unwrap());
                let (read, wait) = (&Barrier::new(LOGS.len()), &places);
                let saved = thread::scope(|scope| {
                    let save = |at: usize| {
                        let all = move || {
                            read.wait();
                        };
                        scope.spawn(move || wait[at].save(&mut Log(LOGS[at], &all)))
                    };
                    let all: [_; 8] = std::array::from_fn(save);
                    all.map(|one| one.join().unwrap())
                });
                let done: Vec<_> = (0..LOGS.len()).filter(|at| saved[*at].is_ok()).collect();
                assert_eq!(done.len(), 1, "round {round}: {saved:?}");
                let log = done[0].to_string();
                assert_eq!(files(folder), only(&[("log.zip", &log)]));
            });
        }
    }
    /// Others can be faster between any two steps. Only the file that the user
    /// agreed to lose is gone afterwards.
    #[test]
    fn no_step_loses_the_file_of_somebody_else() {
        const LOG: &str = "log.zip";
        // When it happens: before the old file leaves, before the new one comes,
        // or after that. Without a text, the file is removed.
        type Case = (
            &'static [(u8, &'static str, Option<&'static str>)],
            Result<(), &'static str>,
            &'static [(&'static str, &'static str)],
        );
        let cases: [Case; 9] = [
            (&[], Ok(()), &[(LOG, "log")]),
            (&[(2, LOG, Some("2"))], Ok(()), &[(LOG, "2")]),
            (&[(2, LOG, None)], Ok(()), &[]),
            (&[(0, LOG, None)], Err("没有覆盖"), &[]),
            (&[(0, LOG, Some("0"))], Err("没有覆盖"), &[(LOG, "0")]),
            (
                &[(0, LOG, Some("0")), (2, LOG, None)],
                Err("没有覆盖"),
                &[(LOG, "0")],
            ),
            (
                &[(0, LOG, Some("0")), (2, LOG, Some("2"))],
                Err("「log 2.zip」"),
                &[("log 2.zip", "2"), (LOG, "0")],
            ),
            (
                &[(1, LOG, Some("1"))],
                Err("「log 2.zip」"),
                &[("log 2.zip", "old"), (LOG, "1")],
            ),
            (
                &[(1, LOG, Some("1")), (1, "log 2.zip", Some("3"))],
                Err("「log 3.zip」"),
                &[("log 2.zip", "3"), ("log 3.zip", "old"), (LOG, "1")],
            ),
        ];
        for ((all, result, left), way) in cases
            .into_iter()
            .flat_map(|case| [(case, Way::Swap), (case, Way::Move)])
        {
            with_folder(|folder| {
                fs::write(folder.join(LOG), "old").unwrap();
                let place = Place::choose(folder.join(LOG)).unwrap();
                let stage = place.folder.private("stage").unwrap();
                let between = all.iter().any(|other| other.0 == 1);
                // To exchange them is one step. Not every disk can do it.
                if way == Way::Swap && (between || stage.way().unwrap() != way) {
                    return;
                }
                let others = |step| {
                    for (_, name, text) in all.iter().filter(|other| other.0 == step) {
                        match text {
                            Some(text) => put(&folder.join(name), text),
                            None => fs::remove_file(folder.join(name)).unwrap(),
                        }
                    }
                };
                let mut new = stage.create(NEW).unwrap();
                new.write_all(b"log").unwrap();
                others(0);
                let traded = if between {
                    place.folder.rename(LOG, &stage, OLD).unwrap();
                    others(1);
                    stage.give(NEW, &place.folder, &place.name)
                } else {
                    place.trade(&stage, way, NEW, OLD)
                };
                others(2);
                let settled = place.settle(&stage, way, &new, traded);
                match result {
                    Ok(()) => settled.unwrap(),
                    Err(text) => {
                        let problem = settled.unwrap_err().to_string();
                        let told = problem.contains("没有覆盖") && problem.contains(text);
                        assert!(told, "{way:?} {all:?}: {problem}");
                    }
                }
                // The new file is only removed at the end.
                let mut now = files(folder);
                now.retain(|file| *file != ("stage/new".into(), "log".into()));
                assert_eq!(now, only(left), "{way:?} {all:?}");
            });
        }
    }
    /// A disk does not have to keep others out of the private folder. What they
    /// put there is not the log, and it is not ours to remove.
    #[test]
    fn only_the_new_file_gets_the_name() {
        for (before, text) in [None, Some("old")]
            .into_iter()
            .flat_map(|before| [(before, None), (before, Some("theirs"))])
        {
            with_folder(|folder| {
                let file = folder.join("log.zip");
                if let Some(text) = before {
                    fs::write(&file, text).unwrap();
                }
                let place = Place::choose(file).unwrap();
                let saved = save(&place, false, &|| {
                    let mut all = fs::read_dir(folder).unwrap().flatten();
                    let stage = all.find(|file| file.path().is_dir()).unwrap().path();
                    fs::remove_file(stage.join(NEW)).unwrap();
                    if let Some(text) = text {
                        fs::write(stage.join(NEW), text).unwrap();
                    }
                });
                let (problem, mut left) = (saved.unwrap_err().to_string(), files(folder));
                assert!(problem.contains("移动或替换"), "{problem}");
                if let Some(text) = text {
                    let (name, theirs) = left.remove(0);
                    assert_eq!(theirs, text);
                    assert!(problem.contains(name.strip_suffix("/new").unwrap()));
                }
                let before = before.map(|text| ("log.zip", text));
                assert_eq!(left, only(before.as_slice()));
            });
        }
    }
    /// Where no name can be given without the danger to replace a file, only
    /// one that nobody has is safe.
    #[test]
    fn a_file_stays_if_it_cannot_be_replaced_safely() {
        with_folder(|folder| {
            let file = folder.join("log.zip");
            fs::write(&file, "old").unwrap();
            fs::write(folder.join("log 2.zip"), "another").unwrap();
            let place = Place::choose(file).unwrap();
            let stage = place.folder.private("stage").unwrap();
            let mut new = stage.create(NEW).unwrap();
            new.write_all(b"log").unwrap();
            let saved = place.replace(&stage, Way::Create, &new).unwrap();
            assert_eq!(saved, folder.join("log 3.zip"));
            let all = [
                ("log 2.zip", "another"),
                ("log 3.zip", "log"),
                ("log.zip", "old"),
            ];
            let mut left = files(folder);
            left.retain(|(name, _)| name != "stage/new");
            assert_eq!(left, only(&all));
        });
    }
    /// As on a FAT disk of Windows.
    #[test]
    fn a_file_can_get_another_number_on_the_way() {
        for way in [Way::Swap, Way::Move] {
            with_folder(|folder| {
                let file = folder.join("log.zip");
                fs::write(&file, "old").unwrap();
                let mut place = Place::choose(file.clone()).unwrap();
                place.before.as_mut().unwrap().1 += 1;
                let stage = place.folder.private("stage").unwrap();
                if way == Way::Swap && stage.way().unwrap() != way {
                    return;
                }
                let mut new = stage.create(NEW).unwrap();
                new.write_all(b"log").unwrap();
                assert_eq!(place.replace(&stage, way, &new).unwrap(), file);
                assert_eq!(files(folder), only(&[("log.zip", "log")]));
            });
        }
    }
    /// Whoever takes it between the last look and the end keeps it.
    #[test]
    fn a_new_name_replaces_nothing() {
        with_folder(|path| {
            let folder = Folder::open(path).unwrap();
            fs::write(path.join("log.zip"), "of the user").unwrap();
            drop(folder.create("part").unwrap());
            let taken = folder.give("part", &folder, OsStr::new("log.zip"));
            assert_eq!(taken.unwrap_err().kind(), ErrorKind::AlreadyExists);
            folder.remove("part").unwrap();
            assert_eq!(files(path), only(&[("log.zip", "of the user")]));
        });
    }
    /// Not every disk can rename a file without the danger to replace another
    /// one. What has the name then is a copy.
    #[cfg(unix)]
    #[test]
    fn a_copy_is_whole_and_replaces_nothing() {
        struct Broken;
        impl Read for Broken {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(ErrorKind::BrokenPipe.into())
            }
        }
        with_folder(|path| {
            let folder = Folder::open(path).unwrap();
            let fill = |name: &str, mut from: &mut dyn Read| {
                let filled = folder.fill(OsStr::new(name), &mut from);
                filled.map_err(|e| e.kind())
            };
            assert_eq!(fill("log.zip", &mut &b"log"[..]), Ok(()));
            let another = fill("log.zip", &mut &b"another"[..]);
            assert_eq!(another, Err(ErrorKind::AlreadyExists));
            let broken = fill("part.zip", &mut b"part".chain(Broken));
            assert_eq!(broken, Err(ErrorKind::BrokenPipe));
            assert_eq!(files(path), only(&[("log.zip", "log"), ("part.zip", "")]));
        });
    }
    /// A link leads to another place, and a pipe never ends.
    #[cfg(unix)]
    #[test]
    fn only_a_file_can_be_replaced() {
        let folder = |path: &Path| fs::create_dir(path).unwrap();
        let link = |path: &Path| std::os::unix::fs::symlink("file", path).unwrap();
        let pipe = |path: &Path| {
            let made = std::process::Command::new("mkfifo").arg(path).status();
            assert!(made.unwrap().success());
        };
        let others: [&dyn Fn(&Path); 3] = [&folder, &link, &pipe];
        for make in others {
            with_folder(|folder| {
                let path = folder.join("log.zip");
                fs::write(folder.join("file"), "of the user").unwrap();
                let place = Place::choose(path.clone()).unwrap();
                make(&path);
                let kind = || fs::symlink_metadata(&path).unwrap().file_type();
                let before = kind();
                let problem = Place::choose(path.clone()).err().unwrap();
                assert!(problem.to_string().contains("换一个名称"), "{problem}");
                let problem = save(&place, false, &|| {}).unwrap_err();
                assert!(problem.to_string().contains("没有覆盖"), "{problem}");
                assert_eq!(kind(), before);
                assert_eq!(fs::read_dir(folder).unwrap().count(), 2);
                let text = fs::read_to_string(folder.join("file")).unwrap();
                assert_eq!(text, "of the user");
            });
        }
    }
    /// Some folders take files, but do not show which ones are there.
    #[cfg(unix)]
    #[test]
    fn a_folder_does_not_have_to_be_listed() {
        use std::os::unix::fs::PermissionsExt;
        with_folder(|folder| {
            let file = folder.join("log.zip");
            let allow = |mode| fs::set_permissions(folder, fs::Permissions::from_mode(mode));
            allow(0o300).unwrap();
            let place = Place::choose(file.clone());
            let saved = place.and_then(|place| save(&place, false, &|| {}));
            allow(0o700).unwrap();
            assert_eq!(saved.unwrap(), file);
            assert_eq!(files(folder), only(&[("log.zip", "log")]));
        });
    }
    /// A session can hold anything that its tools have read.
    #[test]
    fn a_file_is_new_and_private() {
        with_folder(|folder| {
            let path = folder.join("part");
            fs::write(&path, "of the user").unwrap();
            let folder = Folder::open(folder).unwrap();
            assert!(folder.create("part").is_err());
            assert_eq!(fs::read_to_string(&path).unwrap(), "of the user");
            folder.remove("part").unwrap();
            let file = folder.create("part").unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = file.metadata().unwrap().permissions().mode();
                assert_eq!(mode & 0o777, 0o600);
            }
            drop(file);
        });
    }
    /// Whoever may rename the new folder can put another one there.
    #[cfg(unix)]
    #[test]
    fn a_log_is_only_written_where_nobody_else_can_be() {
        use std::os::unix::fs::PermissionsExt;
        with_folder(|folder| {
            let (file, path) = (folder.join("log.zip"), folder.join("stage"));
            let place = Place::choose(file.clone()).unwrap();
            let stage = place.folder.private("stage").unwrap();
            let mode = fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700);
            for mode in [0o710, 0o701, 0o700] {
                let allowed = fs::Permissions::from_mode(mode);
                fs::set_permissions(&path, allowed).unwrap();
                let mut new = stage.create(NEW).unwrap();
                let saved = place.save_from(&stage, &mut new, &mut &b"log"[..]);
                assert_eq!(saved.is_ok(), mode == 0o700);
                assert_eq!(file.exists(), mode == 0o700);
                let _ = stage.remove(NEW);
            }
        });
    }
}
