//! Where the user wants a file. By the time it is there, another program can
//! have moved the folder, or written a file of that name.

use anyhow::{Result, bail, ensure};
use std::{
    ffi::OsString,
    io::{self, ErrorKind, Read},
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
    time::SystemTime,
};
use uuid::Uuid;

pub struct Place {
    pub path: PathBuf,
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
        Ok(Self {
            folder: Folder::open(folder)?,
            name: name.to_owned(),
            before: state(&path)?,
            path,
        })
    }
    /// Save all that can be read. Returns the number of bytes.
    pub fn save(&self, from: &mut impl Read) -> Result<u64> {
        // An interrupted download must not look like a complete archive. The
        // name is new, because the folder belongs to the user.
        let part = format!(".dsh-export-{}.part", Uuid::new_v4());
        let mut file = self.folder.create(&part)?;
        let saved = (|| {
            let bytes = io::copy(from, &mut file)?;
            file.sync_all()?;
            let folder = self.path.parent();
            ensure!(
                folder.is_some_and(|path| self.folder.is_at(path)),
                "所选文件夹已被移动或替换"
            );
            // Of two exports that replace one file, the second has to see that
            // the first one did.
            static NAMING: Mutex<()> = Mutex::new(());
            let _naming = NAMING.lock().unwrap_or_else(PoisonError::into_inner);
            let agreed = self.before.is_some() && state(&self.path)? == self.before;
            let named = if agreed {
                self.folder.rename(&part, &self.name)
            } else {
                self.folder.rename_new(&part, &self.name)
            };
            match named {
                Err(e) if e.kind() == ErrorKind::AlreadyExists => {
                    bail!("选好位置后，同名文件有变化，没有覆盖")
                }
                named => named?,
            }
            Ok(bytes)
        })();
        if saved.is_err() {
            let _ = self.folder.remove(&part);
        }
        saved
    }
}
/// What tells a file from the next one of its name: the size, the last change,
/// when it was made, and its number. A number can be used again.
type State = (u64, SystemTime, Option<SystemTime>, u64);
fn state(path: &Path) -> io::Result<Option<State>> {
    match look(path) {
        Ok((file, number)) => {
            let made = file.created().ok();
            Ok(Some((file.len(), file.modified()?, made, number)))
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// A folder that stays the same one, whatever happens to its path.
#[cfg(unix)]
use unix::{Folder, look};
#[cfg(unix)]
mod unix {
    use rustix::{
        fs::{
            AtFlags, Mode, OFlags, RenameFlags, open, openat, renameat, renameat_with, statat,
            unlinkat,
        },
        io::Errno,
    };
    use std::{
        ffi::OsStr,
        fs::{File, Metadata},
        io::{self, ErrorKind},
        os::unix::fs::MetadataExt,
        path::Path,
    };

    pub fn look(path: &Path) -> io::Result<(Metadata, u64)> {
        let file = path.symlink_metadata()?;
        let number = file.ino();
        Ok((file, number))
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
        /// A new file that nobody else can read, like the session that it is
        /// for.
        pub fn create(&self, name: impl AsRef<OsStr>) -> io::Result<File> {
            let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC;
            Ok(openat(&self.0, name.as_ref(), flags, Mode::RUSR | Mode::WUSR)?.into())
        }
        /// Replaces the file that has the name.
        pub fn rename(&self, from: &str, to: &OsStr) -> io::Result<()> {
            Ok(renameat(&self.0, from, &self.0, to)?)
        }
        /// Fails if there is a file of that name.
        pub fn rename_new(&self, from: &str, to: &OsStr) -> io::Result<()> {
            match renameat_with(&self.0, from, &self.0, to, RenameFlags::NOREPLACE) {
                // Not every file system can do that. An empty file takes the
                // name first, which fails as well if there is one.
                Err(Errno::NOTSUP | Errno::INVAL | Errno::NOSYS) => {
                    self.fill(&self.create(to)?, from, to)
                }
                done => Ok(done?),
            }
        }
        /// Replaces the empty file that holds the name. Another program can
        /// have written to it, or have put its own there.
        pub fn fill(&self, own: &File, from: &str, to: &OsStr) -> io::Result<()> {
            if !self.holds(own, to)? {
                return Err(ErrorKind::AlreadyExists.into());
            }
            let named = self.rename(from, to);
            if named.is_err() {
                self.free(own, to);
            }
            named
        }
        /// Removes the empty file, unless it is used by now.
        pub fn free(&self, own: &File, name: &OsStr) {
            if matches!(self.holds(own, name), Ok(true)) {
                let _ = self.remove(name);
            }
        }
        fn holds(&self, own: &File, name: &OsStr) -> io::Result<bool> {
            let own = own.metadata()?;
            let there = match statat(&self.0, name, AtFlags::SYMLINK_NOFOLLOW) {
                Err(Errno::NOENT) => return Ok(false),
                there => there?,
            };
            // The types differ between systems.
            #[allow(clippy::unnecessary_cast)]
            let there = (there.st_dev as u64, there.st_ino as u64);
            Ok(own.len() == 0 && (own.dev(), own.ino()) == there)
        }
        pub fn remove(&self, name: impl AsRef<OsStr>) -> io::Result<()> {
            Ok(unlinkat(&self.0, name.as_ref(), AtFlags::empty())?)
        }
    }
}
/// Windows has no names relative to a folder, but lets nobody move a folder
/// that is open without FILE_SHARE_DELETE.
#[cfg(windows)]
use windows::{Folder, look};
#[cfg(windows)]
mod windows {
    use std::{
        ffi::OsStr,
        fs::{self, File, Metadata, OpenOptions},
        io,
        os::windows::fs::OpenOptionsExt,
        path::{Path, PathBuf},
    };

    /// Only an open file tells its number. Like this, nobody else is kept from
    /// it, and it does not have to be readable.
    pub fn look(path: &Path) -> io::Result<(Metadata, u64)> {
        let file = OpenOptions::new()
            .access_mode(0)
            // FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT
            .custom_flags(0x0220_0000)
            .open(path)?;
        let number = winapi_util::file::information(&file)?.file_index();
        Ok((file.metadata()?, number))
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
        pub fn create(&self, name: &str) -> io::Result<File> {
            File::create_new(self.path.join(name))
        }
        pub fn rename(&self, from: &str, to: &OsStr) -> io::Result<()> {
            fs::rename(self.path.join(from), self.path.join(to))
        }
        pub fn rename_new(&self, from: &str, to: &OsStr) -> io::Result<()> {
            let from = tempfile::TempPath::try_from_path(self.path.join(from))?;
            Ok(from.persist_noclobber(self.path.join(to))?)
        }
        pub fn remove(&self, name: &str) -> io::Result<()> {
            fs::remove_file(self.path.join(name))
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
    use std::{ffi::OsStr, fs, sync::Barrier, thread, time::Duration};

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
    fn save(place: &Place, early: bool, others: &dyn Fn()) -> Result<u64> {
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
    fn with_folder(test: impl FnOnce(&Path)) {
        let folder = std::env::temp_dir().join(format!("dsh-test-{}", Uuid::new_v4()));
        fs::create_dir(&folder).unwrap();
        test(&folder);
        fs::remove_dir_all(folder).unwrap();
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
                    assert_eq!(files(folder), []);
                } else {
                    assert_eq!(saved.unwrap(), 3);
                    assert_eq!(files(folder), [("chosen/log.zip".into(), "log".into())]);
                }
            });
        }
    }
    /// The user agreed to lose the file that was there, and no other.
    #[test]
    fn a_file_replaces_only_what_it_was_chosen_to_replace() {
        let open = |file: &Path| fs::File::options().write(true).open(file).unwrap();
        let set = |file: &Path, time| open(file).set_modified(time).unwrap();
        // Either the time or the size tells.
        let later = |file: &Path| set(file, SystemTime::now() + Duration::from_secs(60));
        let write = |file: &Path| {
            let before = state(file).unwrap();
            fs::write(file, "another").unwrap();
            if let Some(before) = before {
                set(file, before.1);
            }
        };
        // A copy can have all but the number.
        let replace = |file: &Path| {
            let (new, old) = (file.with_extension("new"), fs::metadata(file).unwrap());
            fs::write(&new, "new").unwrap();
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
            let old = state(file).unwrap().unwrap();
            remove(file);
            thread::sleep(Duration::from_millis(20));
            fs::write(file, "new").unwrap();
            set(file, old.1);
        };
        let others: [&dyn Fn(&Path); 7] =
            [&|_| {}, &remove, &write, &later, &replace, &again, &made];
        for (before, others, kept) in [
            (None, others[0], None),
            (Some("old"), others[0], None),
            (Some("old"), others[1], None),
            (None, others[2], Some("another")),
            (Some("old"), others[2], Some("another")),
            (Some("old"), others[3], Some("old")),
            (Some("old"), others[4], Some("new")),
            (Some("old"), others[5], Some("new")),
            (Some("old"), others[6], Some("old")),
        ] {
            with_folder(|folder| {
                let file = folder.join("log.zip");
                if let Some(text) = before {
                    fs::write(&file, text).unwrap();
                }
                let place = Place::choose(file.clone()).unwrap();
                let saved = save(&place, false, &|| others(&file));
                if kept.is_some() {
                    assert!(saved.unwrap_err().to_string().contains("没有覆盖"));
                } else {
                    saved.unwrap();
                }
                let text = kept.unwrap_or("log").to_owned();
                assert_eq!(files(folder), [("log.zip".into(), text)]);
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
                assert_eq!(files(folder), [("log.zip".into(), log)]);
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
            let taken = folder.rename_new("part", OsStr::new("log.zip"));
            assert_eq!(taken.unwrap_err().kind(), ErrorKind::AlreadyExists);
            let _ = folder.remove("part");
            assert_eq!(files(path), [("log.zip".into(), "of the user".into())]);
        });
    }
    /// Where nothing can refuse to replace a file, an empty one takes the name.
    /// It can be gone, or be the file of somebody else, when it is replaced.
    #[cfg(unix)]
    #[test]
    fn an_empty_file_holds_the_name() {
        const NAME: &str = "log.zip";
        let replace = |path: &Path| {
            fs::write(path.join("new"), "").unwrap();
            fs::rename(path.join("new"), path.join(NAME)).unwrap();
        };
        let write = |path: &Path| fs::write(path.join(NAME), "theirs").unwrap();
        let remove = |path: &Path| fs::remove_file(path.join(NAME)).unwrap();
        let lose = |path: &Path| fs::remove_file(path.join("part")).unwrap();
        let others: [&dyn Fn(&Path); 5] = [&|_| {}, &replace, &write, &remove, &lose];
        let results = [
            (Ok(()), Some("log")),
            (Err(ErrorKind::AlreadyExists), Some("")),
            (Err(ErrorKind::AlreadyExists), Some("theirs")),
            (Err(ErrorKind::AlreadyExists), None),
            (Err(ErrorKind::NotFound), None),
        ];
        let all = others.into_iter().zip(results);
        for ((others, (result, left)), given_up) in
            all.flat_map(|case| [(case, false), (case, true)])
        {
            with_folder(|path| {
                let folder = Folder::open(path).unwrap();
                fs::write(path.join("part"), "log").unwrap();
                let own = folder.create(NAME).unwrap();
                others(path);
                let left = if given_up {
                    folder.free(&own, OsStr::new(NAME));
                    left.filter(|text| *text != "log")
                } else {
                    let filled = folder.fill(&own, "part", OsStr::new(NAME));
                    assert_eq!(filled.map_err(|e| e.kind()), result);
                    left
                };
                let _ = folder.remove("part");
                let left = left.map(|text| (NAME.into(), text.into()));
                assert_eq!(files(path), Vec::from_iter(left));
            });
        }
    }
    /// Some folders take files, but do not show which ones are there.
    #[cfg(unix)]
    #[test]
    fn a_folder_does_not_have_to_be_listed() {
        use std::os::unix::fs::PermissionsExt;
        with_folder(|folder| {
            let allow = |mode| fs::set_permissions(folder, fs::Permissions::from_mode(mode));
            allow(0o300).unwrap();
            let place = Place::choose(folder.join("log.zip"));
            let saved = place.and_then(|place| save(&place, false, &|| {}));
            allow(0o700).unwrap();
            assert_eq!(saved.unwrap(), 3);
            assert_eq!(files(folder), [("log.zip".into(), "log".into())]);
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
}
