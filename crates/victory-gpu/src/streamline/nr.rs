//! DLSS Neural Rendering, as far as what is public goes (`VICTORY_DLSS_NR=1`).
//!
//! What is public: Streamline's header names the feature (`kFeatureDLSS_NR`,
//! 1004) and three buffer types (70, 71 and 72: the colour in, the colour out,
//! an optional control mask; [`super::abi`] has them). Streamline's own
//! functions answer for the feature once its plugin loads
//! (`slGetFeatureRequirements`, `slIsFeatureSupported`), and the support
//! answer, the requirements Streamline states (its OS and driver minimums
//! included) and the buffer tags it says are required are what this module
//! reports.
//!
//! What is not public: the options structure, the evaluate parameters, the
//! presets and the programming guide. So no evaluate call is made and no
//! function pointer of the plugin is bound: no public header names one, and a
//! name that is not in a public header does not go in this code. What this
//! module does is take stock, so that the log reads as a checklist on the day
//! the header arrives:
//!
//! - the plugin and the model are NVIDIA's files, supplied outside this
//!   repository and never fetched by this project; they are looked for in the
//!   folder Streamline loads every plugin from (`VICTORY_STREAMLINE_DIR`);
//! - each one found has its Authenticode signature checked. A file whose
//!   digest no longer matches its signature (`HashMismatch`: rebuilt after it
//!   was signed) is refused by NVIDIA's own loader, which is a different story
//!   from "not supported on this GPU", and is said apart from it;
//! - [`evaluate`] says what is present and what is missing, once, and fails.
//!
//! Know your copies: nothing here touches a frame. The files are read by the
//! signature check at the start (the model is large; the check runs once, only
//! with the switch on, from the thread that starts Streamline), and the
//! evaluate hook reads a structure that was filled at the start.

use std::path::Path;

/// The plugin Streamline loads for feature 1004, in the folder it loads every
/// plugin from. It is never named to Streamline: the interposer finds it by the
/// feature id added to the list handed to `slInit`.
pub(super) const PLUGIN: &str = "sl.dlss_nr.dll";
/// The model the plugin loads beside itself.
pub(super) const MODEL: &str = "nvngx_dlssnr.dll";

/// What the signature check found on one file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Signature {
    /// Signed, and the file matches its signature.
    Valid,
    /// Signed, but the file's digest does not match: it was changed after it
    /// was signed. NVIDIA's loader refuses such a file.
    HashMismatch,
    /// No signature at all.
    Unsigned,
    /// Any other answer of the check (an untrusted chain, an unreadable
    /// file), with its code.
    Refused(i32),
}

impl Signature {
    /// `WinVerifyTrust`'s answer as a [`Signature`]; 0 is valid.
    pub(super) fn from_code(code: i32) -> Self {
        use windows_sys::Win32::Foundation::{TRUST_E_BAD_DIGEST, TRUST_E_NOSIGNATURE};
        match code {
            0 => Signature::Valid,
            TRUST_E_BAD_DIGEST => Signature::HashMismatch,
            TRUST_E_NOSIGNATURE => Signature::Unsigned,
            other => Signature::Refused(other),
        }
    }

    /// For the log.
    fn text(self) -> String {
        match self {
            Signature::Valid => "signature valid".into(),
            Signature::HashMismatch => {
                "signature HashMismatch (changed after it was signed; NVIDIA's loader refuses it)"
                    .into()
            }
            Signature::Unsigned => "not signed".into(),
            Signature::Refused(code) => format!("signature not accepted ({:#x})", code as u32),
        }
    }
}

/// One of NVIDIA's two files, as found in the folder.
#[derive(Clone, Debug)]
pub(super) struct Part {
    pub(super) name: &'static str,
    /// Its size in bytes; `None`: not in the folder.
    pub(super) size: Option<u64>,
    /// Its signature, checked only for a file that is there.
    pub(super) signature: Option<Signature>,
}

impl Part {
    /// There, and signed as NVIDIA's loader will accept it.
    fn usable(&self) -> bool {
        self.size.is_some() && self.signature == Some(Signature::Valid)
    }

    /// One line: the file, its size and its signature, or that it is absent.
    fn line(&self) -> String {
        match (self.size, self.signature) {
            (Some(size), Some(signature)) => format!(
                "{} present ({} bytes), {}",
                self.name,
                size,
                signature.text()
            ),
            (Some(size), None) => format!(
                "{} present ({} bytes), signature not checked",
                self.name, size
            ),
            (None, _) => format!("{} not found", self.name),
        }
    }
}

/// What the start found out about neural rendering: kept in the plan so that
/// the evaluate hook and `victory upscaler-check` read what was asked once.
#[derive(Clone, Debug)]
pub(super) struct Status {
    /// The folder searched (`VICTORY_STREAMLINE_DIR`).
    pub(super) dir: String,
    /// The plugin, then the model.
    pub(super) parts: [Part; 2],
    /// `slIsFeatureSupported` said yes for feature 1004 on this GPU.
    pub(super) supported: bool,
    /// Streamline's requirements for the feature (OS and driver detected and
    /// needed), as it states them; `None`: it did not answer.
    pub(super) requirements: Option<String>,
    /// The buffer tags Streamline says are required, by name; `None`: it did
    /// not answer (an empty list is an answer: none named).
    pub(super) tags: Option<Vec<&'static str>>,
}

/// Looks for the plugin and the model in `dir`, and runs `signature` (the
/// Authenticode check: `WinVerifyTrust`'s code for a path) on each one found.
/// Reads no content itself: a stat for the size, then the check.
pub(super) fn inspect(dir: &Path, signature: impl Fn(&Path) -> i32) -> [Part; 2] {
    [PLUGIN, MODEL].map(|name| {
        let path = dir.join(name);
        // A stat, not a read: a file, and its size.
        let size = std::fs::metadata(&path)
            .ok()
            .filter(|m| m.is_file())
            .map(|m| m.len());
        let signature = size.map(|_| Signature::from_code(signature(&path)));
        Part {
            name,
            size,
            signature,
        }
    })
}

/// Says what [`inspect`] found, at the start: each file at `info`, and one
/// `warn` naming the folder and both file names when either is absent or not
/// validly signed. The run goes on exactly as though neural rendering had
/// never been mentioned.
pub(super) fn log_files(dir: &Path, parts: &[Part; 2]) {
    for part in parts {
        tracing::info!(folder = %dir.display(), "DLSS Neural Rendering: {}", part.line());
    }
    if parts.iter().all(Part::usable) {
        return;
    }
    // A changed file is said apart from a missing one: the first is a file
    // that was rebuilt after signing, not a card or a driver that lacks it.
    let changed: Vec<&str> = parts
        .iter()
        .filter(|p| p.signature == Some(Signature::HashMismatch))
        .map(|p| p.name)
        .collect();
    if !changed.is_empty() {
        tracing::warn!(
            "DLSS Neural Rendering: {} was changed after NVIDIA signed it (HashMismatch), so NVIDIA's loader will refuse it; \
             that is the file, not this GPU or the driver",
            changed.join(" and ")
        );
    }
    tracing::warn!(
        folder = %dir.display(),
        "DLSS Neural Rendering is asked for (VICTORY_DLSS_NR) but {} and {} are not both there and validly signed in that folder; \
         neural rendering stays off and the run goes on as without it",
        PLUGIN,
        MODEL
    );
}

/// The evaluate call, which is not made: the options header
/// is not public, so there is no options structure to fill
/// and no evaluate parameter to name. Fails with that reason, and says once
/// what is present and what is missing, so that the log is the checklist on
/// the day the header lands. Called where the feature for an upscale is
/// chosen: neural rendering is its own feature id on the same viewport, not
/// another Ray Reconstruction. Any thread that records an upscale.
pub(super) fn evaluate(status: &Status) -> Result<(), String> {
    once!(
        info,
        supported = status.supported,
        "DLSS Neural Rendering: asked for, nothing drawn by it yet. Present: {}. Missing: neural rendering's options header \
         (the options structure, the evaluate parameters, the presets) and its programming guide, which are not public; \
         buffer types 70, 71 and 72 are declared and no tags are made for them until then",
        present_text(status)
    );
    Err("neural rendering's options are not public yet (needs the options header)".into())
}

/// What is there, in a few words, for [`evaluate`]'s line.
fn present_text(status: &Status) -> String {
    let parts: Vec<String> = status.parts.iter().map(Part::line).collect();
    format!(
        "{}; {}; Streamline says feature 1004 is {}",
        parts[0],
        parts[1],
        if status.supported {
            "supported here"
        } else {
            "not supported here"
        }
    )
}

/// The lines `victory upscaler-check` prints for neural rendering: whether
/// Streamline supports it here, the requirements it states (OS and driver
/// minimums included), the tags it says are required, and each file with its
/// signature.
pub(super) fn check_lines(status: &Status) -> Vec<String> {
    let mut lines = vec![format!(
        "DLSS Neural Rendering (VICTORY_DLSS_NR=1): {} on this GPU",
        if status.supported {
            "supported"
        } else {
            "NOT supported"
        }
    )];
    lines.push(format!(
        "  Streamline's requirements: {}",
        status.requirements.as_deref().unwrap_or("not answered")
    ));
    lines.push(match status.tags.as_deref() {
        None => "  required buffer tags: not answered".to_owned(),
        Some([]) => "  required buffer tags: none named".to_owned(),
        Some(tags) => format!("  required buffer tags: {}", tags.join(", ")),
    });
    for part in &status.parts {
        lines.push(format!("  {} (in {})", part.line(), status.dir));
    }
    if status
        .parts
        .iter()
        .any(|p| p.signature == Some(Signature::HashMismatch))
    {
        lines.push("  a HashMismatch means the file was changed after NVIDIA signed it and NVIDIA's loader refuses it: not a card or driver answer".into());
    }
    lines.push("  no evaluate call is made: the options header is not public".into());
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder of our own under the temp folder, with files of invented
    /// bytes (never NVIDIA's).
    fn folder(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("victory-nr-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn signature_codes_are_told_apart() {
        use windows_sys::Win32::Foundation::{TRUST_E_BAD_DIGEST, TRUST_E_NOSIGNATURE};
        assert_eq!(Signature::from_code(0), Signature::Valid);
        assert_eq!(
            Signature::from_code(TRUST_E_BAD_DIGEST),
            Signature::HashMismatch
        );
        assert_eq!(
            Signature::from_code(TRUST_E_NOSIGNATURE),
            Signature::Unsigned
        );
        assert_eq!(Signature::from_code(-5), Signature::Refused(-5));
        // a changed file is not described as a missing or an unsupported one
        assert!(Signature::HashMismatch.text().contains("HashMismatch"));
        assert!(!Signature::Unsigned.text().contains("HashMismatch"));
    }

    #[test]
    fn inspect_finds_what_is_there_and_checks_only_that() {
        let dir = folder("inspect");
        // neither file: absent, and the signature check is never run
        let parts = inspect(&dir, |_| panic!("no file, no check"));
        assert!(
            parts
                .iter()
                .all(|p| p.size.is_none() && p.signature.is_none())
        );
        assert_eq!([parts[0].name, parts[1].name], [PLUGIN, MODEL]);
        // the plugin alone, rebuilt after signing
        std::fs::write(dir.join(PLUGIN), [1u8; 7]).unwrap();
        let parts = inspect(&dir, |_| windows_sys::Win32::Foundation::TRUST_E_BAD_DIGEST);
        assert_eq!(
            (parts[0].size, parts[0].signature),
            (Some(7), Some(Signature::HashMismatch))
        );
        assert_eq!((parts[1].size, parts[1].signature), (None, None));
        // a folder that is not there at all: the same as empty
        let parts = inspect(&dir.join("none"), |_| 0);
        assert!(parts.iter().all(|p| p.size.is_none()));
        // a folder named like the file is not the file
        std::fs::create_dir_all(dir.join(MODEL)).unwrap();
        assert!(inspect(&dir, |_| 0)[1].size.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_check_says_what_streamline_and_the_files_answered() {
        let dir = folder("lines");
        std::fs::write(dir.join(PLUGIN), [0u8; 3]).unwrap();
        let status = Status {
            dir: dir.display().to_string(),
            parts: inspect(&dir, |_| 0),
            supported: true,
            requirements: Some("OS a (needs b), driver c (needs d)".into()),
            tags: Some(vec!["input colour"]),
        };
        let text = check_lines(&status).join("\n");
        assert!(
            text.contains("supported on this GPU") && text.contains("driver c (needs d)"),
            "{text}"
        );
        assert!(
            text.contains("sl.dlss_nr.dll present (3 bytes), signature valid"),
            "{text}"
        );
        assert!(text.contains("nvngx_dlssnr.dll not found"), "{text}");
        assert!(
            text.contains("no evaluate call is made: the options header is not public"),
            "{text}"
        );
        // a missing answer is not "none named"
        let mut silent = status;
        silent.tags = None;
        assert!(
            check_lines(&silent)
                .join(
                    "
"
                )
                .contains("required buffer tags: not answered")
        );
        silent.tags = Some(Vec::new());
        assert!(
            check_lines(&silent)
                .join(
                    "
"
                )
                .contains("required buffer tags: none named")
        );
        let status = silent;
        // the evaluate call never succeeds, and says why
        assert!(evaluate(&status).unwrap_err().contains("not public yet"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
