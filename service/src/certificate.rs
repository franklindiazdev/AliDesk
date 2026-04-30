// The certificate the https is served with: the administrator's, if the settings have one, or else one made here
// the first time and kept in a folder of root's. Nobody vouches for one made here, so the browser warns of it: who
// logs in can compare its fingerprint, which is told over SSH. So it is not changed for as long as it can be used
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rcgen::{
    CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, IsCa, KeyPair, KeyUsagePurpose,
    PKCS_ECDSA_P256_SHA256, date_time_ymd,
};
use ring::digest::{SHA256, digest};
use tokio_rustls::rustls::client::verify_server_cert_signed_by_trust_anchor;
use tokio_rustls::rustls::crypto::{self, CryptoProvider};
use tokio_rustls::rustls::pki_types::pem::{self, PemObject};
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer, UnixTime};
use tokio_rustls::rustls::server::ParsedCertificate;
use tokio_rustls::rustls::version::{TLS12, TLS13};
use tokio_rustls::rustls::{CertificateError, Error, InconsistentKeys, RootCertStore, ServerConfig};

use crate::Settings;
use crate::settings::is_missing;

#[derive(Debug)]
pub struct Certificate {
    pub tls: Arc<ServerConfig>,
    // Its SHA-256 as browsers show it (`AB:CD:…`), to be compared. Only of one made here: the browser knows by itself
    // whether to trust the administrator's
    pub fingerprint: Option<String>,
}

const DAY: Duration = Duration::from_secs(24 * 60 * 60);

// How long one made here lasts: the most that Apple's systems take
const LASTS: Duration = Duration::from_secs(825 * DAY.as_secs());

// How long before it was made it begins, for browsers whose clock is behind this machine's
const EARLIER: Duration = DAY;

// With that much left, or less, another is made
const LEFT: Duration = Duration::from_secs(30 * DAY.as_secs());

// Where those made here are kept, in the folder of the service's state
const CERTIFICATE: &str = "certificate.pem";
const KEY: &str = "key.pem";

// `state` is the folder where one made here is kept, and `names` what this machine is reached by (names and
// addresses), which go in it as it is made: one that is there already is kept, even if the names are others now
pub fn load(settings: &Settings, state: &Path, names: &[String]) -> Result<Certificate, String> {
    // (that neither is without the other was seen to as the settings were read)
    if let (Some(certificate), Some(key)) = (&settings.certificate, &settings.key) {
        let (tls, _) = server_config(certificate, key).map_err(Fault::said)?;
        return Ok(Certificate { tls, fingerprint: None });
    }
    own(state, names, SystemTime::now())
}

// The cryptography of the https, named here: by itself rustls takes one only for as long as no other crate of the
// program brings a second
pub(crate) fn cryptography() -> CryptoProvider {
    // It is deprecated because it has no way of agreeing on keys that a quantum computer could not undo one day. The
    // one that has is aws-lc-rs, which AliDesk does without
    #[expect(deprecated)]
    crypto::ring::default_provider()
}

// What is wrong with a certificate and its key, for the log
enum Fault {
    // With them: they are not there, or no browser will ever take them again
    Theirs(String),
    // With something else, and they may be good once it is put right
    Other(String),
}

impl Fault {
    fn said(self) -> String {
        match self {
            Fault::Theirs(why) | Fault::Other(why) => why,
        }
    }
}

// The one made here, or a new one if there is none or it is no longer good. Its fingerprint is all that people have to
// know it by, so it is not replaced for what may pass: then the service does not start, and says why
fn own(state: &Path, names: &[String], now: SystemTime) -> Result<Certificate, String> {
    let (certificate, key) = (state.join(CERTIFICATE), state.join(KEY));
    match kept(&certificate, &key, now) {
        Ok(kept) => return Ok(kept),
        Err(Fault::Other(why)) => return Err(why),
        Err(Fault::Theirs(why)) if certificate.exists() || key.exists() => {
            eprintln!("Another certificate is made: {why}");
        }
        Err(Fault::Theirs(_)) => {} // the first time
    }
    make(names, now, &certificate, &key)?;
    kept(&certificate, &key, now).map_err(Fault::said)
}

fn kept(certificate: &Path, key: &Path, now: SystemTime) -> Result<Certificate, Fault> {
    let (tls, first) = server_config(certificate, key)?;
    let shown = certificate.display();
    // (a second more than what has to be left, as it is still good in the last one)
    for at in [now, now + LEFT + Duration::from_secs(1)] {
        trusted_at(&first, at).map_err(|error| match error {
            Error::InvalidCertificate(CertificateError::Expired | CertificateError::ExpiredContext { .. }) => {
                Fault::Theirs(format!("{shown} has {} days left, or less", LEFT.as_secs() / DAY.as_secs()))
            }
            Error::InvalidCertificate(CertificateError::NotValidYet | CertificateError::NotValidYetContext { .. }) => {
                Fault::Other(format!(
                    "{shown} has not begun yet: this machine's clock is wrong, or was as it was made. If it was, \
                     remove it and another is made"
                ))
            }
            error => Fault::Other(format!("{shown} was not made here ({error}): set certificate and key to use it")),
        })?;
    }
    let bytes: Vec<String> = digest(&SHA256, &first).as_ref().iter().map(|byte| format!("{byte:02X}")).collect();
    Ok(Certificate { tls, fingerprint: Some(bytes.join(":")) })
}

// Whether who trusts that certificate, and no other, would take it at that time
fn trusted_at(certificate: &CertificateDer<'static>, at: SystemTime) -> Result<(), Error> {
    let mut trusted = RootCertStore::empty();
    trusted.add(certificate.clone())?;
    let algorithms = cryptography().signature_verification_algorithms.all;
    // (a clock before 1970 is as wrong as one in 1970)
    let at = UnixTime::since_unix_epoch(at.duration_since(UNIX_EPOCH).unwrap_or_default());
    let certificate = ParsedCertificate::try_from(certificate)?;
    verify_server_cert_signed_by_trust_anchor(&certificate, &trusted, &[], at, algorithms)
}

fn make(names: &[String], now: SystemTime, certificate: &Path, key: &Path) -> Result<(), String> {
    let cant = |error| format!("A certificate can't be made for {names:?}: {error}");
    let since_1970 = now.duration_since(UNIX_EPOCH).map_err(|_| "This machine's clock is before 1970".to_owned())?;
    let mut asked = CertificateParams::new(names).map_err(cant)?;
    asked.distinguished_name = DistinguishedName::new();
    asked.distinguished_name.push(DnType::CommonName, "AliDesk");
    asked.not_before = date_time_ymd(1970, 1, 1) + since_1970 - EARLIER;
    asked.not_after = asked.not_before + LASTS;
    // Of a server, and one that can't sign others: a browser that was told to trust it trusts nothing else
    asked.is_ca = IsCa::ExplicitNoCa;
    asked.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    asked.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    let its_key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).map_err(cant)?;
    let made = asked.self_signed(&its_key).map_err(cant)?;

    // Both are written before either takes its place: with a full disk, what there was stays. If the power goes
    // between the two, the next start finds a key that is not the certificate's, and makes both again
    let key_beside = write_beside(key, 0o600, &its_key.serialize_pem())?;
    let certificate_beside = write_beside(certificate, 0o644, &made.pem()).inspect_err(|_| {
        let _ = fs::remove_file(&key_beside);
    })?;
    for (beside, path) in [(key_beside, key), (certificate_beside, certificate)] {
        fs::rename(&beside, path).map_err(|error| cant_write(path, error))?;
    }
    Ok(())
}

// Writes what will be `path` in a file beside it, whole and on the disk, or leaves none. It is made with its mode,
// so that there is no time in which others can open it
fn write_beside(path: &Path, mode: u32, text: &str) -> Result<PathBuf, String> {
    let beside = path.with_extension("new");
    let write = || {
        // One that was left halfway by a start that was cut
        match fs::remove_file(&beside) {
            Err(error) if error.kind() != ErrorKind::NotFound => return Err(error),
            _ => {}
        }
        let mut file = OpenOptions::new().write(true).create_new(true).mode(mode).open(&beside)?;
        let written = file.write_all(text.as_bytes()).and_then(|()| file.sync_all());
        if written.is_err() {
            let _ = fs::remove_file(&beside);
        }
        written
    };
    write().map_err(|error| cant_write(path, error))?;
    Ok(beside)
}

fn cant_write(path: &Path, error: std::io::Error) -> String {
    format!("{} can't be written: {error}", path.display())
}

// What https is spoken with, with the certificate and the key of those files (PEM), and the certificate itself: the
// first of its file, which may have after it the ones that vouch for it
fn server_config(certificate: &Path, key: &Path) -> Result<(Arc<ServerConfig>, CertificateDer<'static>), Fault> {
    let (shown, shown_key) = (certificate.display(), key.display());
    let read = |path: &Path| {
        fs::read(path).map_err(|error| {
            let why = format!("{} can't be read: {error}", path.display());
            let missing = error.kind() == ErrorKind::NotFound && is_missing(path);
            if missing { Fault::Theirs(why) } else { Fault::Other(why) }
        })
    };
    // (what the library says of what is not well written has in it what is written there, which may be the key)
    let chain: Vec<CertificateDer> = CertificateDer::pem_slice_iter(&read(certificate)?)
        .collect::<Result<_, _>>()
        .map_err(|_| Fault::Theirs(format!("{shown} is not well formed PEM")))?;
    let first = chain.first().cloned();
    let first = first.ok_or_else(|| Fault::Theirs(format!("{shown} has no certificate in it, in PEM")))?;
    let its_key = PrivateKeyDer::from_pem_slice(&read(key)?).map_err(|error| {
        Fault::Theirs(match error {
            pem::Error::NoItemsFound => format!("{shown_key} has no private key in it, in PEM and with no password"),
            // (the older kind of key with a password is read as one that is badly written)
            _ => format!("{shown_key} is not well formed PEM, or has a password"),
        })
    })?;

    // Told apart from what is wrong with one of them alone, as it is the usual mistake
    let cant = |error| {
        Fault::Theirs(match error {
            Error::InconsistentKeys(InconsistentKeys::KeyMismatch) => {
                format!("{shown_key} is not the key of the certificate in {shown} (the first, if it has several)")
            }
            Error::InvalidCertificate(why) => format!("{shown} is not a certificate that can be used: {why}"),
            error => format!("{shown}, with the key {shown_key}, can't be used: {error}"),
        })
    };
    let mut tls = ServerConfig::builder_with_provider(Arc::new(cryptography()))
        .with_protocol_versions(&[&TLS13, &TLS12])
        .map_err(cant)?
        .with_no_client_auth()
        .with_single_cert(chain, its_key)
        .map_err(cant)?;
    // Not h2, whatever the browser prefers: a WebSocket needs the connection for itself
    tls.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok((Arc::new(tls), first))
}

#[cfg(test)]
mod tests {
    use std::fs::Permissions;
    use std::os::unix::fs::{PermissionsExt, symlink};

    use tokio_rustls::rustls::client::verify_server_name;
    use tokio_rustls::rustls::pki_types::ServerName;

    use super::*;
    use crate::front::tests::Folder;

    const SECOND: Duration = Duration::from_secs(1);

    const NAMES: [&str; 3] = ["machine", "10.0.0.9", "fe80::1"];

    fn names() -> Vec<String> {
        NAMES.map(str::to_owned).to_vec()
    }

    // The certificate in a file
    fn in_file(path: &Path) -> CertificateDer<'static> {
        CertificateDer::from_pem_slice(&fs::read(path).unwrap()).unwrap()
    }

    fn is_good(certificate: &CertificateDer<'static>, at: SystemTime) -> bool {
        trusted_at(certificate, at).is_ok()
    }

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o7777
    }

    // A certificate as an administrator would have it, of a kind that is never made here, in two files. The
    // settings that say so
    fn administrators(folder: &Folder, named: &str) -> Settings {
        let key = KeyPair::generate().unwrap(); // P-384
        let certificate = CertificateParams::new(vec!["desk.example".to_owned()]).unwrap().self_signed(&key).unwrap();
        let files = [folder.0.join(format!("{named}.pem")), folder.0.join(format!("{named}.key"))];
        fs::write(&files[0], certificate.pem()).unwrap();
        fs::write(&files[1], key.serialize_pem()).unwrap();
        let [certificate, key] = files;
        Settings { certificate: Some(certificate), key: Some(key), ..Settings::default() }
    }

    #[test]
    fn one_is_made_the_first_time_and_kept() {
        let folder = Folder::new("made");
        let first = load(&Settings::default(), &folder.0, &names()).unwrap();
        let (certificate, key) = (folder.0.join(CERTIFICATE), folder.0.join(KEY));
        assert_eq!((mode(&certificate), mode(&key)), (0o644, 0o600));

        let made = in_file(&certificate);
        // P-256: the curve's own name (1.2.840.10045.3.1.7), in what is said of the key
        let parsed = ParsedCertificate::try_from(&made).unwrap();
        let curve = [0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07];
        assert!(parsed.subject_public_key_info().windows(curve.len()).any(|bytes| bytes == curve));
        for name in NAMES {
            verify_server_name(&parsed, &ServerName::try_from(name).unwrap()).unwrap();
        }
        verify_server_name(&parsed, &ServerName::try_from("other").unwrap()).unwrap_err();

        // The fingerprint as browsers and openssl write it
        let shown = first.fingerprint.unwrap();
        let bytes: Vec<u8> = shown.split(':').map(|byte| u8::from_str_radix(byte, 16).unwrap()).collect();
        assert_eq!(bytes, digest(&SHA256, &made).as_ref());
        assert_eq!(shown, shown.to_ascii_uppercase());

        // The second start has the same one, and nothing else is left beside them
        let second = load(&Settings::default(), &folder.0, &names()).unwrap();
        assert_eq!(second.fingerprint.unwrap(), shown);
        let mut files: Vec<_> = fs::read_dir(&folder.0).unwrap().map(|file| file.unwrap().file_name()).collect();
        files.retain(|file| file != "viewer" && file != "Cargo.toml"); // (the test folder's own)
        files.sort_unstable();
        assert_eq!(files, [CERTIFICATE, KEY]);
    }

    #[test]
    fn one_about_to_end_is_made_again() {
        let folder = Folder::new("ends");
        let now = SystemTime::now();
        let first = own(&folder.0, &names(), now).unwrap().fingerprint;
        let made = in_file(&folder.0.join(CERTIFICATE));
        assert!(is_good(&made, now));

        // When it ends, and that it lasts 825 days
        let begins = now - EARLIER;
        assert!(is_good(&made, begins) && !is_good(&made, begins - 2 * SECOND));
        let ends = begins + 825 * DAY;
        assert!(is_good(&made, ends - 2 * SECOND) && !is_good(&made, ends + 2 * SECOND));

        let later = own(&folder.0, &names(), ends - 30 * DAY - 2 * SECOND).unwrap();
        assert_eq!(later.fingerprint, first, "with over 30 days left it is another");
        let later = own(&folder.0, &names(), ends - 30 * DAY).unwrap();
        assert_ne!(later.fingerprint, first, "with 30 days left it is the same");
        let another = in_file(&folder.0.join(CERTIFICATE));
        assert!(is_good(&another, ends + 700 * DAY));
    }

    #[test]
    fn a_fault_that_passes_does_not_replace_it() {
        let folder = Folder::new("passing");
        let now = SystemTime::now();
        let first = own(&folder.0, &names(), now).unwrap().fingerprint;
        let same = || assert_eq!(own(&folder.0, &names(), now).unwrap().fingerprint, first);

        // The clock is two days behind, or before there were certificates
        for behind in [now - 2 * DAY, UNIX_EPOCH, UNIX_EPOCH - DAY] {
            let why = own(&folder.0, &names(), behind).unwrap_err();
            assert!(why.contains(CERTIFICATE) && why.contains("clock"), "{why}");
            same();
        }
        // Either file can't be read for a while: a link that leads to itself, or to a disk that is not there
        for file in [CERTIFICATE, KEY] {
            let (path, aside) = (folder.0.join(file), folder.0.join("aside"));
            for link in [file, "gone/file.pem"] {
                fs::rename(&path, &aside).unwrap();
                symlink(link, &path).unwrap();
                let why = own(&folder.0, &names(), now).unwrap_err();
                assert!(why.starts_with(&format!("{} can't be read: ", path.display())), "{why}");
                fs::rename(&aside, &path).unwrap();
                same();
            }
        }
    }

    #[test]
    fn one_that_was_not_made_here_is_not_replaced() {
        // An administrator who put theirs where those made here are, and not in the settings
        let folder = Folder::new("put-there");
        let (authority, key) = (KeyPair::generate().unwrap(), KeyPair::generate().unwrap());
        let mut of_authority = CertificateParams::new(Vec::new()).unwrap();
        of_authority.distinguished_name.push(DnType::CommonName, "An authority");
        let signed = CertificateParams::new(names()).unwrap();
        let signed = signed.signed_by(&key, &rcgen::Issuer::from_params(&of_authority, &authority)).unwrap();
        fs::write(folder.0.join(CERTIFICATE), signed.pem()).unwrap();
        fs::write(folder.0.join(KEY), key.serialize_pem()).unwrap();
        let why = load(&Settings::default(), &folder.0, &names()).unwrap_err();
        assert!(why.contains("not made here"), "{why}");
        assert_eq!(fs::read_to_string(folder.0.join(KEY)).unwrap(), key.serialize_pem());
    }

    #[test]
    fn one_that_is_damaged_is_made_again() {
        let folder = Folder::new("damaged");
        let start = || load(&Settings::default(), &folder.0, &names()).unwrap().fingerprint.unwrap();
        let (certificate, key) = (folder.0.join(CERTIFICATE), folder.0.join(KEY));
        let mut last = start();
        let other = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap().serialize_pem();
        let whole = fs::read_to_string(&certificate).unwrap();
        for (file, says) in [
            (&certificate, Some("")),
            (&certificate, Some(&whole[..whole.len() / 2])),
            (&certificate, None),
            (&key, Some("")),
            (&key, Some(other.as_str())), // as if the power had gone between one file and the other
            (&key, None),
        ] {
            match says {
                Some(says) => fs::write(file, says).unwrap(),
                None => fs::remove_file(file).unwrap(),
            }
            let made = start();
            assert_ne!(made, last, "{} {says:?}", file.display());
            assert_eq!(start(), made);
            assert_eq!(mode(&key), 0o600);
            last = made;
        }
    }

    #[test]
    fn what_an_interrupted_start_left_is_not_in_the_way() {
        let folder = Folder::new("left");
        // One that others can read: the key is not written in it, but in one of its own
        let left = folder.0.join(KEY).with_extension("new");
        fs::write(&left, "half a key").unwrap();
        fs::set_permissions(&left, Permissions::from_mode(0o644)).unwrap();
        load(&Settings::default(), &folder.0, &names()).unwrap();
        assert_eq!(mode(&folder.0.join(KEY)), 0o600);
        assert!(!left.exists());
    }

    #[test]
    fn where_it_can_not_be_written_is_said() {
        let folder = Folder::new("nowhere");
        let state = folder.0.join("gone");
        let why = load(&Settings::default(), &state, &names()).unwrap_err();
        assert!(why.starts_with(&format!("{} can't be written: ", state.join(KEY).display())), "{why}");
        let why = load(&Settings::default(), &folder.0, &["máquina".to_owned()]).unwrap_err();
        assert!(why.contains("máquina"), "{why}");
        // Nothing is left half written: with the certificate's place taken, neither is there
        let state = folder.0.join("half");
        fs::create_dir_all(state.join(CERTIFICATE).with_extension("new")).unwrap();
        load(&Settings::default(), &state, &names()).unwrap_err();
        assert!(!state.join(KEY).exists() && !state.join(CERTIFICATE).exists());
    }

    #[test]
    fn the_one_of_the_administrator_is_used() {
        let folder = Folder::new("theirs");
        let loaded = load(&administrators(&folder, "desk"), &folder.0, &names()).unwrap();
        assert_eq!(loaded.fingerprint, None);
        assert_eq!(loaded.tls.alpn_protocols, [b"http/1.1"]);
        assert!(!folder.0.join(CERTIFICATE).exists() && !folder.0.join(KEY).exists(), "one was made too");
    }

    #[test]
    fn a_key_of_another_certificate_is_said() {
        let folder = Folder::new("another");
        let (one, other) = (administrators(&folder, "one"), administrators(&folder, "other"));
        let mixed = Settings { key: other.key.clone(), ..one.clone() };
        let why = load(&mixed, &folder.0, &names()).unwrap_err();
        let shown = |path: &Option<std::path::PathBuf>| path.as_ref().unwrap().display().to_string();
        assert!(why.contains(&shown(&one.certificate)) && why.contains(&shown(&other.key)), "{why}");
        assert!(why.contains("is not the key of"), "{why}");
    }

    #[test]
    fn what_is_wrong_with_the_administrators_is_said() {
        let folder = Folder::new("wrong");
        let good = administrators(&folder, "good");
        let file = |named: &str, says: &str| {
            let path = folder.0.join(named);
            fs::write(&path, says).unwrap();
            Some(path)
        };
        let secret = "MC4CAQAwBQYDK2VwBCIEI";
        let half = format!("-----BEGIN PRIVATE KEY-----\n{secret}\n");
        let locked = format!("-----BEGIN ENCRYPTED PRIVATE KEY-----\n{secret}AA\n-----END ENCRYPTED PRIVATE KEY-----\n");
        for (settings, named, why) in [
            (Settings { certificate: file("empty.pem", ""), ..good.clone() }, "empty.pem", "no certificate"),
            (Settings { certificate: good.key.clone(), ..good.clone() }, "good.key", "no certificate"),
            (Settings { key: good.certificate.clone(), ..good.clone() }, "good.pem", "no private key"),
            (Settings { key: file("locked.key", &locked), ..good.clone() }, "locked.key", "password"),
            (Settings { key: file("half.key", &half), ..good.clone() }, "half.key", "PEM"),
            (Settings { key: Some(folder.0.join("gone.key")), ..good.clone() }, "gone.key", "can't be read"),
        ] {
            let said = load(&settings, &folder.0, &names()).unwrap_err();
            assert!(said.contains(named) && said.contains(why), "{named}: {said}");
            assert!(!said.contains(secret), "{said}");
        }
    }
}
