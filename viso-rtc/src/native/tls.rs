//! TLS on a connection to a TURN server: rustls over Graviola's crypto,
//! the server trusted as the system trusts it. Graviola is written for
//! aarch64 and x86_64 alone; elsewhere TLS is not carried, and a server's
//! other URLs serve.

#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
pub(super) use carried::Tls;
#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
pub(crate) use carried::trust;
#[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
pub(super) use none::Tls;
#[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
pub(crate) use none::trust;

#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
mod carried {
    use std::io::{self, Read, Write};
    use std::sync::{Arc, Mutex, PoisonError};

    use rustls::client::danger::ServerCertVerifier;
    use rustls::crypto::CryptoProvider;
    use rustls::pki_types::{CertificateDer, ServerName};
    use rustls::{ClientConfig, ClientConnection, RootCertStore};

    /// The most a connection holds sealed or waiting to be: what the TURN
    /// client writes is far less.
    const LIMIT: usize = 1 << 20;

    /// The calls' TLS, made the first time it is wanted.
    static CONFIG: Mutex<Option<Arc<ClientConfig>>> = Mutex::new(None);

    /// The roots trusted in place of the system's, where any are named.
    static ROOTS: Mutex<Vec<CertificateDer<'static>>> = Mutex::new(Vec::new());

    /// Trusts the certificate `der` in place of the system's trust, from
    /// the next connection on.
    pub(crate) fn trust(der: Vec<u8>) {
        ROOTS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(CertificateDer::from(der));
        *CONFIG.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }

    /// The TLS a connection to a server carries.
    pub(in crate::native) struct Tls {
        connection: ClientConnection,
    }

    impl Tls {
        /// TLS to the server named `host`, its first flight sealed into
        /// `out`.
        pub(in crate::native) fn new(host: &str, out: &mut Vec<u8>) -> io::Result<Tls> {
            #[cfg(target_arch = "x86_64")]
            if !graviola::util::is_cpu_supported() {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "the CPU has no AVX2, AES-NI or ADX",
                ));
            }
            let name = ServerName::try_from(host.to_owned()).map_err(io::Error::other)?;
            let mut connection =
                ClientConnection::new(config()?, name).map_err(io::Error::other)?;
            connection.set_buffer_limit(Some(LIMIT));
            let mut tls = Tls { connection };
            tls.pending(out);
            Ok(tls)
        }

        /// Seals `plain` whole into `out`: before the handshake is done, it
        /// is held and sealed once it is.
        pub(in crate::native) fn seal(
            &mut self,
            plain: &[u8],
            out: &mut Vec<u8>,
        ) -> io::Result<()> {
            self.connection.writer().write_all(plain)?;
            self.pending(out);
            Ok(())
        }

        /// Opens `sealed`, what came from the server, into `plain`, and
        /// seals what TLS answers it into `out`. Answers whether the server
        /// closed the connection.
        pub(in crate::native) fn open(
            &mut self,
            mut sealed: &[u8],
            plain: &mut Vec<u8>,
            out: &mut Vec<u8>,
        ) -> io::Result<bool> {
            let mut closed = false;
            while !sealed.is_empty() {
                self.connection.read_tls(&mut sealed)?;
                let state = self
                    .connection
                    .process_new_packets()
                    .map_err(io::Error::other)?;
                let len = state.plaintext_bytes_to_read();
                closed |= state.peer_has_closed();
                if len > 0 {
                    let at = plain.len();
                    plain.resize(at + len, 0);
                    self.connection.reader().read_exact(&mut plain[at..])?;
                }
            }
            self.pending(out);
            Ok(closed)
        }

        /// Seals into `out` what TLS has to send.
        fn pending(&mut self, out: &mut Vec<u8>) {
            while self.connection.wants_write() {
                // Written into memory, which takes all.
                if self.connection.write_tls(out).is_err() {
                    break;
                }
            }
        }
    }

    fn config() -> io::Result<Arc<ClientConfig>> {
        let mut config = CONFIG.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(config) = &*config {
            return Ok(config.clone());
        }
        let provider = Arc::new(rustls_graviola::default_provider());
        let roots = ROOTS.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let verifier = if roots.is_empty() {
            system(provider.clone())?
        } else {
            named(roots, provider.clone())?
        };
        // TLS 1.2 as well as 1.3: TURN servers are often set up long ago.
        let made = Arc::new(
            ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .map_err(io::Error::other)?
                .dangerous()
                .with_custom_certificate_verifier(verifier)
                .with_no_client_auth(),
        );
        *config = Some(made.clone());
        Ok(made)
    }

    /// Trusts those of `roots` alone.
    fn named(
        roots: Vec<CertificateDer<'static>>,
        provider: Arc<CryptoProvider>,
    ) -> io::Result<Arc<dyn ServerCertVerifier>> {
        let mut store = RootCertStore::empty();
        for root in roots {
            store.add(root).map_err(io::Error::other)?;
        }
        let verifier =
            rustls::client::WebPkiServerVerifier::builder_with_provider(Arc::new(store), provider)
                .build()
                .map_err(io::Error::other)?;
        Ok(verifier)
    }

    /// The system's own verifier: its roots, and its policy where it has
    /// one.
    #[cfg(not(target_os = "android"))]
    fn system(provider: Arc<CryptoProvider>) -> io::Result<Arc<dyn ServerCertVerifier>> {
        Ok(Arc::new(
            rustls_platform_verifier::Verifier::new(provider).map_err(io::Error::other)?,
        ))
    }

    /// The system's roots, read where Android keeps them: the updatable
    /// store first, else the system image's.
    #[cfg(target_os = "android")]
    fn system(provider: Arc<CryptoProvider>) -> io::Result<Arc<dyn ServerCertVerifier>> {
        use rustls::pki_types::pem::PemObject;

        let mut roots = Vec::new();
        for dir in [
            "/apex/com.android.conscrypt/cacerts",
            "/system/etc/security/cacerts",
        ] {
            let Ok(entries) = std::fs::read_dir(dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let Ok(certificates) = CertificateDer::pem_file_iter(entry.path()) else {
                    continue;
                };
                roots.extend(certificates.flatten());
            }
            if !roots.is_empty() {
                break;
            }
        }
        // A root the store does not take is passed over.
        let mut store = RootCertStore::empty();
        store.add_parsable_certificates(roots);
        let verifier =
            rustls::client::WebPkiServerVerifier::builder_with_provider(Arc::new(store), provider)
                .build()
                .map_err(io::Error::other)?;
        Ok(verifier)
    }
}

#[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
mod none {
    use std::io;

    pub(crate) fn trust(_der: Vec<u8>) {}

    /// No TLS is carried: none is ever made.
    pub(in crate::native) enum Tls {}

    impl Tls {
        pub(in crate::native) fn new(_host: &str, _out: &mut Vec<u8>) -> io::Result<Tls> {
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "TLS is carried on aarch64 and x86_64 alone",
            ))
        }

        pub(in crate::native) fn seal(&mut self, _: &[u8], _: &mut Vec<u8>) -> io::Result<()> {
            match *self {}
        }

        pub(in crate::native) fn open(
            &mut self,
            _: &[u8],
            _: &mut Vec<u8>,
            _: &mut Vec<u8>,
        ) -> io::Result<bool> {
            match *self {}
        }
    }
}
