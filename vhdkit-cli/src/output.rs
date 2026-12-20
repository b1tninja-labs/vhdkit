//! Where `read` puts its bytes. A file is written under a `.partial-<pid>` name beside the final
//! one and renamed only when it is complete, so the final name never holds part of a result and no
//! existing file is ever written into.

use std::fs::{File, OpenOptions};
use std::io::{IsTerminal as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::PoisonError;

use crate::chain::Opened;
use crate::input::is_device;
use crate::{Failure, PARTIAL};

fn io(what: &str, e: &std::io::Error) -> Failure {
    Failure::io(format!("{what}: {}", e.kind()))
}

/// A handle on standard output that writes bytes unbuffered.
fn stdout_file() -> std::io::Result<File> {
    #[cfg(windows)]
    {
        use std::os::windows::io::AsHandle;
        Ok(File::from(
            std::io::stdout().as_handle().try_clone_to_owned()?,
        ))
    }
    #[cfg(unix)]
    {
        use std::os::fd::AsFd;
        Ok(File::from(std::io::stdout().as_fd().try_clone_to_owned()?))
    }
}

/// Refuse a redirection that writes into one of the images (`>>`, or `1<>`).
fn check_redirect(stdout: &File, opened: &Opened) -> Result<(), Failure> {
    let Ok(meta) = stdout.metadata() else {
        return Ok(()); // A pipe or a console has no file to compare.
    };
    if !meta.is_file() {
        return Ok(());
    }
    let refused = || Failure::usage("standard output is, or may be, one of the input files");
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if opened.inputs.ids.contains(&(meta.dev(), meta.ino())) {
            return Err(refused());
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // std gives no file identity on Windows. An open that shares no writing fails while any
        // handle writes the file, which a redirection onto it would.
        for path in &opened.inputs.paths {
            if OpenOptions::new()
                .read(true)
                .share_mode(1 | 4)
                .open(path)
                .is_err()
            {
                return Err(refused());
            }
        }
    }
    Ok(())
}

/// Whether the existing file starts with the VHDX file type identifier.
fn is_vhdx(file: &mut File) -> bool {
    let mut magic = [0u8; 8];
    std::io::Read::read_exact(file, &mut magic).is_ok() && &magic == b"vhdxfile"
}

/// Refuse to replace an existing output that is one of the input files, compared by identity, or
/// that may be a parent this run never opened.
fn check_existing(path: &Path, opened: &Opened) -> Result<(), Failure> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // Sharing nothing fails while any handle has the file open. This run holds every input open,
        // so a hard link, a short name or another spelling of an input fails here.
        options.share_mode(0);
    }
    let mut file = options.open(path).map_err(|_| {
        Failure::usage("the output is in use, is one of the input files or cannot be opened")
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = file
            .metadata()
            .map_err(|e| io("cannot examine the output", &e))?;
        if opened.inputs.ids.contains(&(meta.dev(), meta.ino())) {
            return Err(Failure::usage("the output is one of the input files"));
        }
    }
    let chain_open = !opened.image.has_parent() || opened.image.parent().is_some();
    if !chain_open && is_vhdx(&mut file) {
        return Err(Failure::usage(
            "the output is a VHDX file that may be a parent of this image; remove it first",
        ));
    }
    Ok(())
}

/// How much is written between flushes to disk. Flushing as it goes keeps the last flush short, so
/// that it cannot outlast the deadline and throw away a complete output.
const SYNC_EVERY: u64 = 256 << 20;

/// The destination of a `read`.
pub enum Sink {
    Stdout(File),
    File {
        file: File,
        partial: PathBuf,
        target: PathBuf,
        force: bool,
        unsynced: u64,
    },
}

impl Sink {
    /// Check the destination and create it (the partial file, for a file).
    pub fn create(output: &str, force: bool, opened: &Opened) -> Result<Self, Failure> {
        if output == "-" {
            if std::io::stdout().is_terminal() {
                return Err(Failure::usage(
                    "refusing to write the bytes of a disk to a terminal",
                ));
            }
            let file = stdout_file().map_err(|e| io("cannot write the output", &e))?;
            check_redirect(&file, opened)?;
            return Ok(Self::Stdout(file));
        }
        // A trailing separator names a directory, which a file cannot replace.
        if output.ends_with('/') || (cfg!(windows) && output.ends_with('\\')) {
            return Err(Failure::usage("the output needs a file name"));
        }
        let target = PathBuf::from(output);
        let name = target
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| Failure::usage("the output needs a file name"))?;
        // A colon would write an alternate data stream of another file; Windows strips a trailing
        // dot or space, which changes the file named.
        if cfg!(windows) && (name.contains(':') || name.ends_with('.') || name.ends_with(' ')) {
            return Err(Failure::usage("the output file name is not usable"));
        }
        if is_device(&target) {
            return Err(Failure::usage("the output is not a regular file"));
        }
        match std::fs::symlink_metadata(&target) {
            Ok(m) => {
                if !m.is_file() {
                    return Err(Failure::usage("the output is not a regular file"));
                }
                if !force {
                    return Err(Failure::usage(
                        "the output exists; pass --force to replace it",
                    ));
                }
                check_existing(&target, opened)?;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(io("cannot examine the output", &e)),
        }
        let partial = target.with_file_name(format!("{name}.partial-{}", std::process::id()));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            // The content of a disk is not for other users by default.
            options.mode(0o600);
        }
        // Register under the lock, so the deadline thread cannot miss a file just created.
        let mut slot = PARTIAL.lock().unwrap_or_else(PoisonError::into_inner);
        let file = options
            .open(&partial)
            .map_err(|e| io("cannot create the output", &e))?;
        *slot = Some(partial.clone());
        drop(slot);
        Ok(Self::File {
            file,
            partial,
            target,
            force,
            unsynced: 0,
        })
    }

    pub fn write(&mut self, bytes: &[u8]) -> Result<(), Failure> {
        let cannot = |e: std::io::Error| io("cannot write the output", &e);
        match self {
            Self::Stdout(file) => file.write_all(bytes).map_err(cannot),
            Self::File { file, unsynced, .. } => {
                file.write_all(bytes).map_err(cannot)?;
                *unsynced += bytes.len() as u64;
                if *unsynced >= SYNC_EVERY {
                    file.sync_data().map_err(cannot)?;
                    *unsynced = 0;
                }
                Ok(())
            }
        }
    }

    /// Give the complete file its name. Without `force` an existing file is never replaced, even one
    /// that appeared while this ran.
    pub fn publish(self) -> Result<(), Failure> {
        let Self::File {
            file,
            partial,
            target,
            force,
            ..
        } = self
        else {
            return Ok(());
        };
        let cannot = |e: std::io::Error| io("cannot finish the output", &e);
        file.sync_all().map_err(cannot)?;
        drop(file);
        let mut slot = PARTIAL.lock().unwrap_or_else(PoisonError::into_inner);
        if force {
            std::fs::rename(&partial, &target).map_err(cannot)?;
        } else {
            match std::fs::hard_link(&partial, &target) {
                Ok(()) => {
                    if std::fs::remove_file(&partial).is_err() {
                        crate::diagnostic("could not remove the .partial name of the output");
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return Err(cannot(e)),
                // No hard links here (FAT, some shares): reserve the name, then replace it.
                Err(_) => {
                    OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(&target)
                        .map_err(cannot)?;
                    std::fs::rename(&partial, &target).map_err(cannot)?;
                }
            }
        }
        *slot = None;
        Ok(())
    }
}
