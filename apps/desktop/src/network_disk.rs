//! Network preferences are independent of settings.json and the account keyring.

#[derive(Clone, PartialEq, Eq, Default)]
pub struct Profile {
    pub proxy: bool,
    pub ip: String,
    pub port: String,
    pub user: String,
    pub password: String,
}

/// Only Ok(None) permits first-run defaults. Err must never select direct.
pub fn load() -> Result<Option<Profile>, ()> {
    #[cfg(windows)]
    {
        disk::load_from(&config_dir()?)
    }
    #[cfg(not(windows))]
    {
        Err(())
    }
}

pub fn save(profile: &Profile) -> Result<(), ()> {
    #[cfg(windows)]
    {
        disk::save_to(&config_dir()?, profile)
    }
    #[cfg(not(windows))]
    {
        let _ = profile;
        Err(())
    }
}

#[cfg(windows)]
fn config_dir() -> Result<std::path::PathBuf, ()> {
    crate::settings::config_dir().filter(|dir| dir.is_absolute()).ok_or(())
}

#[cfg(windows)]
mod disk {
    use super::Profile;
    use std::io::{ErrorKind, Read, Write};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::{fs, path::Path};

    const FILE: &str = "network.dpapi";
    const MARKER: &str = "network.configured";
    const LIMIT: usize = 64 * 1024;

    // Windows may report NotFound for both children of a non-directory.
    fn directory_present(dir: &Path) -> Result<bool, ()> {
        match fs::symlink_metadata(dir) {
            Ok(m) if m.is_dir() => Ok(true),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
            _ => Err(()),
        }
    }

    // Do not mistake broken links, directories or inaccessible files for first use.
    fn file_len(path: &Path) -> Result<Option<u64>, ()> {
        match fs::symlink_metadata(path) {
            Ok(m) if m.is_file() => Ok(Some(m.len())),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            _ => Err(()),
        }
    }

    fn read_blob(dir: &Path) -> Result<Option<Vec<u8>>, ()> {
        if !directory_present(dir)? {
            return Ok(None);
        }
        let path = dir.join(FILE);
        match (file_len(&path)?, file_len(&dir.join(MARKER))?) {
            (None, None) => return Ok(None),
            (Some(_), Some(0)) => (),
            _ => return Err(()),
        }
        let mut file = fs::File::open(path).map_err(|_| ())?;
        let mut size = [0; 4];
        file.read_exact(&mut size).map_err(|_| ())?;
        let len = u32::from_le_bytes(size) as usize;
        if !(1..=LIMIT).contains(&len) {
            return Err(());
        }
        let mut bytes = vec![0; len];
        file.read_exact(&mut bytes).map_err(|_| ())?;
        if file.read(&mut [0]).map_err(|_| ())? != 0 {
            return Err(());
        }
        Ok(Some(bytes))
    }

    fn write_blob(dir: &Path, blob: &[u8]) -> Result<(), ()> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        if !(1..=LIMIT).contains(&blob.len()) {
            return Err(());
        }
        if !directory_present(dir)? {
            fs::create_dir_all(dir).map_err(|_| ())?;
        }
        let marker = dir.join(MARKER);
        let tmp = dir.join(format!("network.{}.{}.tmp", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        let mut out = fs::File::create_new(&tmp).map_err(|_| ())?;
        let publish = || -> Result<(), ()> {
            out.write_all(&(blob.len() as u32).to_le_bytes()).map_err(|_| ())?;
            out.write_all(blob).map_err(|_| ())?;
            out.sync_all().map_err(|_| ())?;
            drop(out);
            // Publish the empty sentinel first. Even an interrupted initial commit
            // must not silently switch a configured client to the default route.
            match file_len(&marker)? {
                None => fs::File::create_new(&marker).and_then(|f| f.sync_all()).map_err(|_| ())?,
                Some(0) => (),
                _ => return Err(()),
            }
            fs::rename(&tmp, dir.join(FILE)).map_err(|_| ())
        };
        let result = publish();
        if result.is_err() {
            let _ = fs::remove_file(tmp);
        }
        result
    }

    // The version, route and all four UTF-8 fields are inside DPAPI. No
    // delimiter escaping, defaults for absent fields, or serializable Profile.
    const MAGIC: &[u8; 4] = b"VKN1";
    fn encode(profile: &Profile) -> Result<Vec<u8>, ()> {
        let fields = [&profile.ip, &profile.port, &profile.user, &profile.password];
        let mut size = MAGIC.len() + 1;
        for field in fields {
            size = size.checked_add(2 + field.len()).filter(|n| *n <= LIMIT).ok_or(())?;
        }
        let mut bytes = Vec::with_capacity(size);
        bytes.extend_from_slice(MAGIC);
        bytes.push(u8::from(profile.proxy));
        for field in fields {
            bytes.extend_from_slice(&(field.len() as u16).to_le_bytes());
            bytes.extend_from_slice(field.as_bytes());
        }
        Ok(bytes)
    }

    fn decode(bytes: &[u8]) -> Result<Profile, ()> {
        let (mode, mut rest) = bytes.strip_prefix(MAGIC).and_then(|b| b.split_first()).ok_or(())?;
        let proxy = match mode {
            0 => false,
            1 => true,
            _ => return Err(()),
        };
        let mut field = || {
            let (len, data) = rest.split_first_chunk::<2>().ok_or(())?;
            let (text, tail) = data.split_at_checked(u16::from_le_bytes(*len) as usize).ok_or(())?;
            rest = tail;
            std::str::from_utf8(text).map_err(|_| ())
        };
        let [ip, port, user, password] = [field()?, field()?, field()?, field()?];
        if !rest.is_empty() {
            return Err(());
        }
        Ok(Profile { proxy, ip: ip.into(), port: port.into(), user: user.into(), password: password.into() })
    }

    pub(super) fn load_from(dir: &Path) -> Result<Option<Profile>, ()> {
        let Some(mut blob) = read_blob(dir)? else { return Ok(None) };
        let plain = dpapi::transform(dir, &mut blob, dpapi::Action::Unprotect)?;
        decode(plain.bytes()).map(Some)
    }

    pub(super) fn save_to(dir: &Path, profile: &Profile) -> Result<(), ()> {
        let mut plain = encode(profile)?;
        let protected = dpapi::transform(dir, &mut plain, dpapi::Action::Protect);
        wipe(&mut plain);
        write_blob(dir, protected?.bytes())
    }

    fn wipe(bytes: &mut [u8]) {
        for byte in bytes {
            // SAFETY: exclusive access to each live byte; do not elide the scrub.
            unsafe { std::ptr::write_volatile(byte, 0) };
        }
    }

    // The existing windows features do not include Win32_Security_Cryptography.
    mod dpapi {
        use std::{
            ffi::c_void,
            path::Path,
            ptr::{null, null_mut},
            slice,
        };

        #[repr(C)]
        struct Blob {
            len: u32,
            data: *mut u8,
        }

        #[link(name = "crypt32")]
        unsafe extern "system" {
            fn CryptProtectData(
                input: *const Blob,
                description: *const u16,
                entropy: *const Blob,
                reserved: *const c_void,
                prompt: *const c_void,
                flags: u32,
                output: *mut Blob,
            ) -> i32;
            fn CryptUnprotectData(
                input: *const Blob,
                description: *mut *mut u16,
                entropy: *const Blob,
                reserved: *const c_void,
                prompt: *const c_void,
                flags: u32,
                output: *mut Blob,
            ) -> i32;
        }
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn LocalFree(ptr: *mut c_void) -> *mut c_void;
        }

        pub(super) enum Action {
            Protect,
            Unprotect,
        }
        pub(super) struct Output(Blob);
        impl Output {
            pub(super) fn bytes(&self) -> &[u8] {
                // SAFETY: only constructed for a successful, non-null DPAPI allocation.
                unsafe { slice::from_raw_parts(self.0.data, self.0.len as usize) }
            }
        }
        impl Drop for Output {
            fn drop(&mut self) {
                // SAFETY: DPAPI returns a uniquely owned LocalAlloc buffer.
                unsafe {
                    super::wipe(slice::from_raw_parts_mut(self.0.data, self.0.len as usize));
                    LocalFree(self.0.data.cast());
                }
            }
        }

        pub(super) fn transform(dir: &Path, bytes: &mut [u8], action: Action) -> Result<Output, ()> {
            const CRYPTPROTECT_UI_FORBIDDEN: u32 = 1;
            // Separate network profiles even for two clients of the same Windows user.
            let mut scope = b"Vorkiri.network.v1\0".to_vec();
            scope.extend_from_slice(dir.file_name().ok_or(())?.as_encoded_bytes());
            let input = Blob { len: bytes.len().try_into().map_err(|_| ())?, data: bytes.as_mut_ptr() };
            let entropy = Blob { len: scope.len().try_into().map_err(|_| ())?, data: scope.as_mut_ptr() };
            let mut out = Blob { len: 0, data: null_mut() };
            // SAFETY: both input buffers live through the synchronous call. No
            // description, UI, or machine-wide flag; use the current user's key.
            let ok = unsafe {
                match action {
                    Action::Protect => {
                        CryptProtectData(&input, null(), &entropy, null(), null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out)
                    }
                    Action::Unprotect => CryptUnprotectData(
                        &input,
                        null_mut(),
                        &entropy,
                        null(),
                        null(),
                        CRYPTPROTECT_UI_FORBIDDEN,
                        &mut out,
                    ),
                }
            };
            if ok == 0 || out.data.is_null() {
                return Err(());
            }
            let result = Output(out);
            if !(1..=super::LIMIT).contains(&(result.0.len as usize)) {
                return Err(());
            }
            Ok(result)
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn isolated(test: impl FnOnce(&Path)) {
            use std::sync::atomic::{AtomicUsize, Ordering};
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let root = std::env::temp_dir().join(format!(
                "vorkiri-network-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&root).unwrap();
            struct Cleanup(std::path::PathBuf);
            impl Drop for Cleanup {
                fn drop(&mut self) {
                    let _ = fs::remove_dir_all(&self.0);
                }
            }
            let root = Cleanup(root);
            test(&root.0.join("Vorkiri-Test"));
        }

        #[test]
        fn strict_profile_round_trip() {
            for p in [Profile::default(), example()] {
                let mut bytes = encode(&p).unwrap();
                assert!(decode(&bytes).is_ok_and(|v| v == p));
                for n in 0..bytes.len() {
                    assert!(decode(&bytes[..n]).is_err());
                }
                bytes.push(0);
                assert!(decode(&bytes).is_err());
                bytes.pop();
                bytes[0] ^= 1;
                assert!(decode(&bytes).is_err());
                bytes[0] ^= 1;
                bytes[4] = 2;
                assert!(decode(&bytes).is_err());
            }
            assert!(encode(&Profile { password: "x".repeat(LIMIT), ..example() }).is_err());
        }

        fn example() -> Profile {
            Profile {
                proxy: true,
                ip: "192.0.2.15".into(),
                port: "1080".into(),
                user: "user-test-ёж".into(),
                password: " test:\n\0secret-ключ ".into(),
            }
        }

        #[test]
        fn rejects_malformed_storage() {
            isolated(|dir| {
                write_blob(dir, b"opaque").unwrap();
                let mut bytes = fs::read(dir.join(FILE)).unwrap();
                bytes.push(0);
                fs::write(dir.join(FILE), &bytes).unwrap();
                assert!(read_blob(dir).is_err());
                for n in 0..bytes.len() - 1 {
                    fs::write(dir.join(FILE), &bytes[..n]).unwrap();
                    assert!(read_blob(dir).is_err());
                }
                fs::write(dir.join(FILE), u32::MAX.to_le_bytes()).unwrap();
                assert!(read_blob(dir).is_err());
                write_blob(dir, b"new").unwrap();
                fs::write(dir.join(MARKER), [1]).unwrap();
                assert!(read_blob(dir).is_err());
                assert!(write_blob(dir, b"blocked").is_err());
                assert_eq!(fs::read_dir(dir).unwrap().count(), 2);
            });
        }

        #[test]
        fn failed_replace_leaves_previous_blob_and_no_temp() {
            use std::os::windows::fs::OpenOptionsExt;
            isolated(|dir| {
                write_blob(dir, b"older").unwrap();
                let lock = fs::OpenOptions::new().read(true).share_mode(0).open(dir.join(FILE)).unwrap();
                assert!(write_blob(dir, b"new").is_err());
                drop(lock);
                assert!(read_blob(dir).unwrap().as_deref() == Some(b"older".as_slice()));
                assert_eq!(fs::read_dir(dir).unwrap().count(), 2);
                write_blob(dir, b"new").unwrap();
                assert!(read_blob(dir).unwrap().as_deref() == Some(b"new".as_slice()));
            });
        }

        #[test]
        fn regular_file_is_not_a_pristine_directory() {
            isolated(|dir| {
                fs::File::create_new(dir).unwrap();
                assert!(load_from(dir).is_err());
                assert!(write_blob(dir, b"opaque").is_err());
            });
        }

        #[test]
        fn absent_and_damaged_profile_are_distinct() {
            isolated(|dir| {
                assert!(matches!(load_from(dir), Ok(None)));
                fs::create_dir(dir).unwrap();
                fs::File::create_new(dir.join(MARKER)).unwrap();
                assert!(load_from(dir).is_err());
                fs::create_dir(dir.join(FILE)).unwrap();
                assert!(load_from(dir).is_err());
            });
        }

        // Only run under a disposable Windows account: redirecting APPDATA
        // isolates our files but does not redirect the OS DPAPI master key.
        #[test]
        #[ignore = "requires isolated Windows user DPAPI"]
        fn user_dpapi_round_trip_tamper_and_replace() {
            isolated(|dir| {
                let p = example();
                save_to(dir, &p).unwrap();
                assert!(load_from(dir).is_ok_and(|v| v.as_ref() == Some(&p)));
                let mut blob = read_blob(dir).unwrap().unwrap();
                for field in [&p.ip, &p.user, &p.password] {
                    assert!(!blob.windows(field.len()).any(|w| w == field.as_bytes()));
                }
                let other = dir.with_file_name("Vorkiri-Other");
                write_blob(&other, &blob).unwrap();
                assert!(load_from(&other).is_err());
                *blob.last_mut().unwrap() ^= 1;
                write_blob(dir, &blob).unwrap();
                assert!(load_from(dir).is_err());
                save_to(dir, &Profile::default()).unwrap();
                assert!(load_from(dir).is_ok_and(|v| v == Some(Profile::default())));
                fs::remove_file(dir.join(FILE)).unwrap();
                assert!(load_from(dir).is_err());
            });
        }

        #[test]
        fn only_pristine_storage_is_unconfigured() {
            isolated(|dir| {
                assert!(matches!(read_blob(dir), Ok(None)));
                assert!(!dir.exists());
                write_blob(dir, b"opaque").unwrap();
                assert!(read_blob(dir).unwrap().as_deref() == Some(b"opaque".as_slice()));
                fs::remove_file(dir.join(FILE)).unwrap();
                assert!(read_blob(dir).is_err());
                write_blob(dir, b"replacement").unwrap();
                fs::remove_file(dir.join(MARKER)).unwrap();
                assert!(read_blob(dir).is_err());
            });
        }
    }
}
