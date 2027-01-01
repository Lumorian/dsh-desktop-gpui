//! Where the user wants a file. By the time it is there, another program can
//! have moved the folder, or written a file of that name.

use anyhow::{Result, bail, ensure};
use std::{
    ffi::OsString,
    io::{self, ErrorKind, Read},
    path::{Path, PathBuf},
    time::SystemTime,
};
use uuid::Uuid;

pub struct Place {
    pub path: PathBuf,
    folder: Folder,
    name: OsString,
    /// The file that the user agreed to replace.
    before: Option<(u64, SystemTime, u64)>,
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
            let now = state(&self.path)?;
            ensure!(
                now.is_none() || now == self.before,
                "选好位置后，同名文件有变化，没有覆盖"
            );
            self.folder.rename(&part, &self.name)?;
            Ok(bytes)
        })();
        if saved.is_err() {
            let _ = self.folder.remove(&part);
        }
        saved
    }
}
/// The size of a file, its last change, and its number.
fn state(path: &Path) -> io::Result<Option<(u64, SystemTime, u64)>> {
    match path.symlink_metadata() {
        Ok(file) => {
            #[cfg(unix)]
            let number = std::os::unix::fs::MetadataExt::ino(&file);
            // Windows only tells it about an open file.
            #[cfg(windows)]
            let number = 0;
            Ok(Some((file.len(), file.modified()?, number)))
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// A folder that stays the same one, whatever happens to its path.
#[cfg(unix)]
use unix::Folder;
#[cfg(unix)]
mod unix {
    use rustix::fs::{AtFlags, Mode, OFlags, open, openat, renameat, unlinkat};
    use std::{ffi::OsStr, fs::File, io, os::unix::fs::MetadataExt, path::Path};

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
        pub fn create(&self, name: &str) -> io::Result<File> {
            let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC;
            Ok(openat(&self.0, name, flags, Mode::RUSR | Mode::WUSR)?.into())
        }
        pub fn rename(&self, from: &str, to: &OsStr) -> io::Result<()> {
            Ok(renameat(&self.0, from, &self.0, to)?)
        }
        pub fn remove(&self, name: &str) -> io::Result<()> {
            Ok(unlinkat(&self.0, name, AtFlags::empty())?)
        }
    }
}
/// Windows has no names relative to a folder, but lets nobody move a folder
/// that is open without FILE_SHARE_DELETE.
#[cfg(windows)]
use windows::Folder;
#[cfg(windows)]
mod windows {
    use std::{
        ffi::OsStr,
        fs::{self, File, OpenOptions},
        io,
        os::windows::fs::OpenOptionsExt,
        path::{Path, PathBuf},
    };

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
        pub fn remove(&self, name: &str) -> io::Result<()> {
            fs::remove_file(self.path.join(name))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, time::Duration};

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
        let set = |file: &Path, time| {
            let file = fs::File::options().write(true).open(file).unwrap();
            file.set_modified(time).unwrap();
        };
        // Either the time or the size tells.
        let later = |file: &Path| set(file, SystemTime::now() + Duration::from_secs(60));
        let write = |file: &Path| {
            let before = state(file).unwrap();
            fs::write(file, "another").unwrap();
            if let Some((_, time, _)) = before {
                set(file, time);
            }
        };
        // Another one can have the same of both.
        let replace = |file: &Path| {
            let (new, old) = (file.with_extension("new"), state(file).unwrap().unwrap());
            fs::write(&new, "new").unwrap();
            set(&new, old.1);
            fs::rename(new, file).unwrap();
        };
        let remove = |file: &Path| fs::remove_file(file).unwrap();
        let others: [&dyn Fn(&Path); 5] = [&|_| {}, &remove, &write, &later, &replace];
        for (before, others, kept) in [
            (None, others[0], None),
            (Some("old"), others[0], None),
            (Some("old"), others[1], None),
            (None, others[2], Some("another")),
            (Some("old"), others[2], Some("another")),
            (Some("old"), others[3], Some("old")),
            (Some("old"), others[4], Some("new")),
        ] {
            if cfg!(windows) && kept == Some("new") {
                continue;
            }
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
