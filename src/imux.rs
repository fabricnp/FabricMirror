use std::fmt;
use std::io::{self, BufReader, Read, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use log::{info, warn};
use rusb::{Context, DeviceHandle};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::sign::{CertifiedKey, SingleCertAndKey};
use rustls::{ClientConfig, ClientConnection, DigitallySignedStruct, SignatureScheme};

const MUX_MAGIC: u32 = 0xFEEDFACE;
const MUX_PROTO_TCP: u32 = 6;
const LOCKDOWND_PORT: u16 = 62078;
const MUX_VERSION: [u8; 20] = *b"\0\0\0\0\0\0\0\x14\0\0\0\x02\0\0\0\0\0\0\0\0";
const MUX_SETUP: [u8; 17] = *b"\0\0\0\x02\0\0\0\x11\xfe\xed\xfa\xce\0\0\xff\xff\x07";

const TCP_FIN: u8 = 0x01;
const TCP_RST: u8 = 0x04;
const TCP_SYN: u8 = 0x02;
const TCP_ACK: u8 = 0x10;

struct LockdownRecord {
    host_id: String,
    system_buid: String,
    client_key: Option<CertifiedKey>,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum TrustError {
    #[error("the device has no valid Trust pairing with this computer")]
    Pairing,
    #[error("the device rejected this host's Trust record")]
    Rejected,
    #[error("the device is locked")]
    Locked,
    #[error("Windows denied access to the pairing record")]
    Inaccessible,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PairingRecordStatus {
    Unknown,
    Missing,
    Invalid,
    Inaccessible,
    Available,
}

impl fmt::Display for PairingRecordStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Unknown => "Trust identity unavailable",
            Self::Missing => "no local Trust record",
            Self::Invalid => "local Trust record unreadable or invalid",
            Self::Inaccessible => "access to Trust record denied",
            Self::Available => "local Trust record available (device validation required)",
        })
    }
}

#[cfg(windows)]
pub(crate) fn probe_pairing_record(serial: &str) -> PairingRecordStatus {
    load_lockdown_records(serial).1
}

pub(crate) fn ensure_pairing_record(serial: &str) -> Result<(), TrustError> {
    match load_lockdown_records(serial).1 {
        PairingRecordStatus::Available => Ok(()),
        PairingRecordStatus::Inaccessible => Err(TrustError::Inaccessible),
        _ => Err(TrustError::Pairing),
    }
}

fn load_lockdown_records(serial: &str) -> (Vec<LockdownRecord>, PairingRecordStatus) {
    if serial.is_empty() || !serial.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-') {
        return (Vec::new(), PairingRecordStatus::Unknown);
    }
    let provider = rustls::crypto::ring::default_provider();
    let _ = provider.clone().install_default();

    let local = std::env::var_os("LOCALAPPDATA").into_iter().flat_map(|path| {
        // Older builds stored their local Trust records under the prototype name.
        let base = PathBuf::from(path);
        [base.join("FabricMirror").join("Lockdown"), base.join("apple-usb-mirror").join("Lockdown")]
    });
    let system = std::env::var_os("PROGRAMDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"))
        .join("Apple")
        .join("Lockdown");
    let names = lockdown_record_names(serial);
    let mut records: Vec<LockdownRecord> = Vec::new();
    let mut invalid = false;
    let mut denied = false;
    for directory in local.chain(std::iter::once(system)) {
        for name in &names {
            let path = directory.join(format!("{name}.plist"));
            let file = match std::fs::File::open(path) {
                Ok(file) => file,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
                    denied = true;
                    continue;
                }
                Err(_) => {
                    invalid = true;
                    continue;
                }
            };
            if let Some(record) = read_lockdown_record(file, &provider) {
                if !records.iter().any(|known| known.host_id == record.host_id && known.system_buid == record.system_buid) {
                    records.push(record);
                }
            } else {
                invalid = true;
            }
        }
    }
    let status = if !records.is_empty() {
        PairingRecordStatus::Available
    } else if denied {
        PairingRecordStatus::Inaccessible
    } else if invalid {
        PairingRecordStatus::Invalid
    } else {
        PairingRecordStatus::Missing
    };
    (records, status)
}

fn lockdown_record_names(serial: &str) -> Vec<String> {
    let compact = serial.replace('-', "");
    if compact.len() == 24 {
        return vec![format!("{}-{}", &compact[..8], &compact[8..]), compact];
    }
    vec![serial.to_owned()]
}

fn read_lockdown_record(file: std::fs::File, provider: &CryptoProvider) -> Option<LockdownRecord> {
    let record = plist::Value::from_reader(BufReader::new(file)).ok()?;
    let record = record.as_dictionary()?;
    let host_id = record.get("HostID")?.as_string()?.to_owned();
    let system_buid = record.get("SystemBUID")?.as_string()?.to_owned();
    let cert_pem = record.get("HostCertificate")?.as_data()?;
    let key_pem = record.get("HostPrivateKey")?.as_data()?;
    let certs = rustls_pemfile::certs(&mut BufReader::new(cert_pem))
        .collect::<Result<Vec<_>, _>>()
        .ok()?;
    let key = rustls_pemfile::private_key(&mut BufReader::new(key_pem)).ok()??;
    let client_key = CertifiedKey::from_der(certs, key, provider).ok()?;

    // A stale record can have a matching certificate but invalid RSA parameters.
    let schemes = provider.signature_verification_algorithms.supported_schemes();
    let signer = client_key.key.choose_scheme(&schemes)?;
    signer.sign(b"FabricMirror Lockdown key check").ok()?;

    Some(LockdownRecord {
        host_id,
        system_buid,
        client_key: Some(client_key),
    })
}

fn build_mux_tcp(
    tx_seq: u16,
    rx_seq: u16,
    sport: u16,
    dport: u16,
    seq: u32,
    ack: u32,
    flags: u8,
    payload: &[u8],
) -> Vec<u8> {
    let total_len = (16 + 20 + payload.len()) as u32;
    let mut pkt = Vec::with_capacity(total_len as usize);
    pkt.extend_from_slice(&MUX_PROTO_TCP.to_be_bytes());
    pkt.extend_from_slice(&total_len.to_be_bytes());
    pkt.extend_from_slice(&MUX_MAGIC.to_be_bytes());
    pkt.extend_from_slice(&tx_seq.to_be_bytes());
    pkt.extend_from_slice(&rx_seq.to_be_bytes());
    pkt.extend_from_slice(&sport.to_be_bytes());
    pkt.extend_from_slice(&dport.to_be_bytes());
    pkt.extend_from_slice(&seq.to_be_bytes());
    pkt.extend_from_slice(&ack.to_be_bytes());
    pkt.push(0x50);
    pkt.push(flags);
    pkt.extend_from_slice(&65535u16.to_be_bytes());
    pkt.extend_from_slice(&0u16.to_be_bytes());
    pkt.extend_from_slice(&0u16.to_be_bytes());
    pkt.extend_from_slice(payload);
    pkt
}

#[derive(Debug)]
struct AcceptAnyDeviceCert;

impl ServerCertVerifier for AcceptAnyDeviceCert {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![
            SignatureScheme::RSA_PKCS1_SHA256,
            SignatureScheme::RSA_PKCS1_SHA384,
            SignatureScheme::RSA_PKCS1_SHA512,
            SignatureScheme::RSA_PSS_SHA256,
            SignatureScheme::ECDSA_NISTP256_SHA256,
            SignatureScheme::ED25519,
        ]
    }
}

struct ImuxTcpStream<I: ImuxBulkIo> {
    io: I,
    sport: u16,
    dport: u16,
    tx_seq: u16,
    rx_seq: u16,
    seq: u32,
    ack: u32,
    rx_buf: Vec<u8>,
    connected: bool,
}

/// Abstract bulk I/O for iOS `usbmux` (Interface 1, `FF/FE/02`).
pub trait ImuxBulkIo {
    fn read_bulk(&self, buf: &mut [u8], timeout: Duration) -> io::Result<usize>;
    fn write_bulk(&self, data: &[u8], timeout: Duration) -> io::Result<()>;
}

impl<I: ImuxBulkIo + ?Sized> ImuxBulkIo for &I {
    fn read_bulk(&self, buf: &mut [u8], timeout: Duration) -> io::Result<usize> {
        I::read_bulk(*self, buf, timeout)
    }

    fn write_bulk(&self, data: &[u8], timeout: Duration) -> io::Result<()> {
        I::write_bulk(*self, data, timeout)
    }
}

pub(crate) struct LockdownSession<I: ImuxBulkIo> {
    stream: ImuxTcpStream<I>,
    tls: Option<ClientConnection>,
    label: &'static str,
    session_id: String,
}

impl<I: ImuxBulkIo> LockdownSession<I> {
    #[cfg(windows)]
    pub(crate) fn developer_mode_status(&mut self) -> io::Result<Option<bool>> {
        let fields = [
            ("Domain", "com.apple.security.mac.amfi"),
            ("Key", "DeveloperModeStatus"),
        ];
        let result = if let Some(conn) = &mut self.tls {
            let mut stream = rustls::Stream::new(conn, &mut self.stream);
            lockdown_request(&mut stream, self.label, "GetValue", &fields)
        } else {
            lockdown_request(&mut self.stream, self.label, "GetValue", &fields)
        }?;
        Ok(result.get("Value").and_then(plist::Value::as_boolean))
    }

    fn stop_session(&mut self) -> io::Result<()> {
        let fields = [("SessionID", self.session_id.as_str())];
        if let Some(mut conn) = self.tls.take() {
            let mut tls = rustls::Stream::new(&mut conn, &mut self.stream);
            if let Err(error) = lockdown_request(&mut tls, self.label, "StopSession", &fields) {
                self.tls = Some(conn);
                return Err(error);
            }
            conn.send_close_notify();
            let _ = conn.write_tls(&mut self.stream);
        } else {
            lockdown_request(&mut self.stream, self.label, "StopSession", &fields)?;
        }
        Ok(())
    }
}

fn lockdown_request(
    stream: &mut (impl Read + Write),
    label: &str,
    name: &str,
    fields: &[(&str, &str)],
) -> io::Result<plist::Dictionary> {
    let mut request = plist::Dictionary::new();
    request.insert("Label".into(), plist::Value::String(label.into()));
    request.insert("Request".into(), plist::Value::String(name.into()));
    for &(key, value) in fields {
        request.insert(key.into(), plist::Value::String(value.into()));
    }
    let mut packet = vec![0; 4];
    plist::Value::Dictionary(request)
        .to_writer_xml(&mut packet)
        .map_err(io::Error::other)?;
    let length = ((packet.len() - 4) as u32).to_be_bytes();
    packet[..4].copy_from_slice(&length);
    stream.write_all(&packet)?;
    stream.flush()?;

    let mut header = [0; 4];
    stream.read_exact(&mut header)?;
    let length = u32::from_be_bytes(header) as usize;
    if length > 16_384 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "oversized Lockdown reply"));
    }
    let mut answer = vec![0; length];
    stream.read_exact(&mut answer)?;
    let response = plist::Value::from_reader_xml(answer.as_slice()).map_err(io::Error::other)?;
    let response = response.into_dictionary().ok_or_else(|| io::Error::other("invalid Lockdown reply"))?;
    if let Some(error) = response.get("Error").and_then(plist::Value::as_string) {
        match error {
            "InvalidHostID" | "InvalidPairRecord" => {
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, TrustError::Rejected));
            }
            "PairingDialogResponsePending" | "UserDeniedPairing" => {
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, TrustError::Pairing));
            }
            "PasswordProtected" | "DeviceLocked" | "EscrowLocked" => {
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, TrustError::Locked));
            }
            _ => {}
        }
        return Err(io::Error::other(format!("Lockdown {name}: {error}")));
    }
    Ok(response)
}

struct RusbMuxIo<'a> {
    handle: &'a DeviceHandle<Context>,
    ep_in: u8,
    ep_out: u8,
}

impl<'a> ImuxBulkIo for RusbMuxIo<'a> {
    fn read_bulk(&self, buf: &mut [u8], timeout: Duration) -> io::Result<usize> {
        self.handle
            .read_bulk(self.ep_in, buf, timeout)
            .map_err(|e| io::Error::new(io::ErrorKind::TimedOut, e.to_string()))
    }

    fn write_bulk(&self, data: &[u8], timeout: Duration) -> io::Result<()> {
        self.handle
            .write_bulk(self.ep_out, data, timeout)
            .map(|_| ())
            .map_err(|e| io::Error::new(io::ErrorKind::Other, e.to_string()))
    }
}

impl<I: ImuxBulkIo> ImuxTcpStream<I> {
    fn new(io: I) -> io::Result<Self> {
        let timeout = Duration::from_millis(500);
        let mut reply = [0u8; 4096];
        for _ in 0..8 {
            if !matches!(io.read_bulk(&mut reply, Duration::from_millis(50)), Ok(n) if n > 0) {
                break;
            }
        }

        io.write_bulk(&MUX_VERSION, timeout)?;
        let count = io.read_bulk(&mut reply, timeout)?;
        if count < 20 || reply[..12] != MUX_VERSION[..12] {
            return Err(io::Error::other("phone did not acknowledge usbmux version 2"));
        }

        io.write_bulk(&MUX_SETUP, timeout)?;

        Ok(Self {
            io,
            sport: 0,
            dport: LOCKDOWND_PORT,
            tx_seq: 1,
            rx_seq: u16::MAX,
            seq: 0,
            ack: 0,
            rx_buf: Vec::new(),
            connected: false,
        })
    }

    fn connect(&mut self, sport: u16) -> io::Result<()> {
        self.sport = sport;
        self.seq = 0;
        self.ack = 0;
        self.rx_buf.clear();
        self.send(TCP_SYN, &[])?;
        self.seq = 1;
        let (flags, sequence, _) = self.receive()?;
        if flags & (TCP_SYN | TCP_ACK) != (TCP_SYN | TCP_ACK) {
            return Err(io::Error::other("no SYN-ACK from Lockdown"));
        }
        self.send_ack(sequence.wrapping_add(1))?;
        self.connected = true;
        Ok(())
    }

    fn send(&mut self, flags: u8, bytes: &[u8]) -> io::Result<()> {
        let packet = build_mux_tcp(self.tx_seq, self.rx_seq, self.sport, self.dport, self.seq, self.ack, flags, bytes);
        self.io.write_bulk(&packet, Duration::from_millis(1000))?;
        self.tx_seq = self.tx_seq.wrapping_add(1);
        self.seq = self.seq.wrapping_add(bytes.len() as u32);
        Ok(())
    }

    fn send_ack(&mut self, ack: u32) -> io::Result<()> {
        self.ack = ack;
        self.send(TCP_ACK, &[])
    }

    fn receive(&mut self) -> io::Result<(u8, u32, Vec<u8>)> {
        let mut raw = [0u8; 16384];
        for _ in 0..20 {
            let n = self.io.read_bulk(&mut raw, Duration::from_millis(1000))?;
            if n < 16 {
                continue;
            }
            self.rx_seq = u16::from_be_bytes(raw[12..14].try_into().unwrap());
            if n < 36 || u32::from_be_bytes(raw[0..4].try_into().unwrap()) != MUX_PROTO_TCP {
                continue;
            }
            let source = u16::from_be_bytes(raw[16..18].try_into().unwrap());
            let dest = u16::from_be_bytes(raw[18..20].try_into().unwrap());
            if source != self.dport || dest != self.sport {
                continue;
            }
            let length = u32::from_be_bytes(raw[4..8].try_into().unwrap()) as usize;
            let payload_start = 16 + usize::from(raw[28] >> 4) * 4;
            if payload_start < 36 || payload_start > length || length > n {
                return Err(io::Error::other("invalid usbmux TCP framing"));
            }
            let flags = raw[29];
            let sequence = u32::from_be_bytes(raw[20..24].try_into().unwrap());
            return Ok((flags, sequence, raw[payload_start..length].to_vec()));
        }
        Err(io::Error::new(io::ErrorKind::TimedOut, "no matching Lockdown packet"))
    }

    fn disconnect(&mut self, flags: u8) {
        if self.connected {
            let _ = self.send(flags, &[]);
            self.connected = false;
        }
    }
}

impl<I: ImuxBulkIo> Read for ImuxTcpStream<I> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        while self.rx_buf.is_empty() {
            let (flags, sequence, data) = self.receive()?;
            if flags & TCP_RST != 0 {
                self.connected = false;
                return Err(io::Error::new(io::ErrorKind::ConnectionReset, "iPhone closed Lockdown"));
            }
            if !data.is_empty() || flags & TCP_FIN != 0 {
                self.send_ack(sequence.wrapping_add(data.len() as u32).wrapping_add(u32::from(flags & TCP_FIN != 0)))?;
                self.rx_buf = data;
            }
            if self.rx_buf.is_empty() && flags & TCP_FIN != 0 {
                return Ok(0);
            }
        }
        let count = out.len().min(self.rx_buf.len());
        out[..count].copy_from_slice(&self.rx_buf[..count]);
        self.rx_buf.drain(..count);
        Ok(count)
    }
}

impl<I: ImuxBulkIo> Write for ImuxTcpStream<I> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.send(TCP_ACK, buf)?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl<I: ImuxBulkIo> Drop for ImuxTcpStream<I> {
    fn drop(&mut self) {
        self.disconnect(TCP_FIN | TCP_ACK);
    }
}

/// Performs `imux` version handshake + `lockdownd` `StartSession` + TLS (`EnableSessionSSL`).
pub fn unlock_imux_session(
    handle: &DeviceHandle<Context>,
    ep_in: u8,
    ep_out: u8,
    serial: &str,
) {
    let io = RusbMuxIo {
        handle,
        ep_in,
        ep_out,
    };
    unlock_imux_with_io(&io, serial);
}

/// Performs `imux` version handshake + `lockdownd` `StartSession` + TLS over any `ImuxBulkIo`.
pub fn unlock_imux_with_io<I: ImuxBulkIo + ?Sized>(io: &I, serial: &str) {
    let _ = start_lockdown_session(io, serial, "FabricMirror");
}

pub(crate) fn start_lockdown_session<I: ImuxBulkIo>(
    io: I,
    serial: &str,
    label: &'static str,
) -> Option<LockdownSession<I>> {
    start_lockdown(io, serial, label, false).inspect_err(|error| warn!("{error}")).ok()
}

pub(crate) fn start_screen_capture<I: ImuxBulkIo>(
    io: I,
    serial: &str,
) -> io::Result<LockdownSession<I>> {
    start_lockdown(io, serial, "iOSScreenCaptureAssistant", true)
}

fn start_lockdown<I: ImuxBulkIo>(
    io: I,
    serial: &str,
    label: &'static str,
    preflight: bool,
) -> io::Result<LockdownSession<I>> {
    let serial = serial.trim_matches('\0').trim();
    if serial.is_empty() || !serial.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-') {
        return Err(io::Error::other("invalid Lockdown device identifier"));
    }
    let (records, availability) = load_lockdown_records(serial);
    if records.is_empty() {
        let error = if availability == PairingRecordStatus::Inaccessible { TrustError::Inaccessible } else { TrustError::Pairing };
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, error));
    }
    let mut stream = ImuxTcpStream::new(io)?;
    if !preflight {
        stream.connect(51234)?;
        return start_with_known_records(stream, label, &records).map(|(session, _)| session);
    }
    run_screen_capture_preflight(stream, &records)
}

fn run_screen_capture_preflight<I: ImuxBulkIo>(
    mut stream: ImuxTcpStream<I>,
    records: &[LockdownRecord],
) -> io::Result<LockdownSession<I>> {
    stream.connect(1)?;
    let kind = lockdown_request(&mut stream, "usbmuxd", "QueryType", &[])?;
    if kind.get("Type").and_then(plist::Value::as_string) != Some("com.apple.mobile.lockdown") {
        return Err(io::Error::other("the phone did not identify its Lockdown service"));
    }
    let (mut preflight, record) = start_with_known_records(stream, "usbmuxd", records)?;
    preflight.stop_session()?;
    preflight.stream.disconnect(TCP_RST);
    info!("usbmuxd preflight completed and closed");

    let mut stream = preflight.stream;
    stream.connect(2)?;
    let mut compatibility_info = Vec::new();
    for key in ["WiFiAddress", "DeviceName", "DeviceClass", "ProductType", "ProductVersion"] {
        let response = lockdown_request(&mut stream, "ideviceinfo", "GetValue", &[("Key", key)])?;
        if matches!(key, "DeviceClass" | "ProductType" | "ProductVersion") {
            if let Some(value) = response.get("Value").and_then(plist::Value::as_string)
                .filter(|value| value.len() <= 32 && value.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b',' | b'-')))
            {
                compatibility_info.push(format!("{key}={value}"));
            }
        }
    }
    stream.disconnect(TCP_RST);
    info!("ideviceinfo device checks completed");
    if !compatibility_info.is_empty() {
        info!("Dock compatibility information {}", compatibility_info.join(", "));
    }

    open_lockdown_session(stream, 3, "iOSScreenCaptureAssistant", record)
}

fn open_lockdown_session<I: ImuxBulkIo>(
    mut stream: ImuxTcpStream<I>,
    port: u16,
    label: &'static str,
    record: &LockdownRecord,
) -> io::Result<LockdownSession<I>> {
    stream.connect(port)?;
    begin_lockdown_session(stream, label, record)
}

fn begin_lockdown_session<I: ImuxBulkIo>(
    mut stream: ImuxTcpStream<I>,
    label: &'static str,
    record: &LockdownRecord,
) -> io::Result<LockdownSession<I>> {
    let (tls, session_id) = start_session(&mut stream, label, record)?;
    Ok(LockdownSession { stream, tls, label, session_id })
}

fn start_with_known_records<'a, I: ImuxBulkIo>(
    mut stream: ImuxTcpStream<I>,
    label: &'static str,
    records: &'a [LockdownRecord],
) -> io::Result<(LockdownSession<I>, &'a LockdownRecord)> {
    for (index, record) in records.iter().enumerate() {
        match start_session(&mut stream, label, record) {
            Ok((tls, session_id)) => return Ok((LockdownSession { stream, tls, label, session_id }, record)),
            Err(error) if index + 1 < records.len() && matches!(
                error.get_ref().and_then(|source| source.downcast_ref::<TrustError>()), Some(TrustError::Rejected)
            ) => info!("The device rejected one pairing record. Trying another local record."),
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(io::ErrorKind::PermissionDenied, TrustError::Pairing))
}

fn start_session<I: ImuxBulkIo>(
    stream: &mut ImuxTcpStream<I>,
    label: &'static str,
    record: &LockdownRecord,
) -> io::Result<(Option<ClientConnection>, String)> {
    let response = lockdown_request(
        stream,
        label,
        "StartSession",
        &[("HostID", &record.host_id), ("SystemBUID", &record.system_buid)],
    )?;
    let session_id = response.get("SessionID").and_then(plist::Value::as_string)
        .ok_or_else(|| io::Error::other("Lockdown returned no session ID"))?.to_owned();
    let tls = if response.get("EnableSessionSSL").and_then(plist::Value::as_boolean) == Some(true) {
        let key = record.client_key.clone().ok_or_else(|| io::Error::other("no Lockdown client key"))?;
        let cfg = ClientConfig::builder()
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(AcceptAnyDeviceCert))
            .with_client_cert_resolver(Arc::new(SingleCertAndKey::from(key)));
        let mut conn = ClientConnection::new(Arc::new(cfg), ServerName::try_from("lockdownd").unwrap())
            .map_err(io::Error::other)?;
        conn.complete_io(stream)?;
        Some(conn)
    } else {
        None
    };
    info!("Lockdown {label} StartSession accepted (TLS={})", tls.is_some());
    Ok((tls, session_id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::VecDeque;

    #[derive(Default)]
    struct MockMuxIo {
        reads: RefCell<VecDeque<Option<Vec<u8>>>>,
        writes: RefCell<Vec<Vec<u8>>>,
    }

    impl ImuxBulkIo for MockMuxIo {
        fn read_bulk(&self, buf: &mut [u8], _timeout: Duration) -> io::Result<usize> {
            let packet = self.reads.borrow_mut().pop_front().flatten()
                .ok_or(io::ErrorKind::TimedOut)?;
            buf[..packet.len()].copy_from_slice(&packet);
            Ok(packet.len())
        }

        fn write_bulk(&self, data: &[u8], _timeout: Duration) -> io::Result<()> {
            self.writes.borrow_mut().push(data.to_vec());
            Ok(())
        }
    }

    #[test]
    fn tries_another_known_record_only_after_the_device_rejects_the_first() {
        for (error, accepts_second) in [("InvalidHostID", true), ("UserDeniedPairing", false), ("PasswordProtected", false)] {
            let io = MockMuxIo::default();
            let port = 1;
            let mut reads = io.reads.borrow_mut();
            reads.extend([None, Some(MUX_VERSION.to_vec()), Some(build_mux_tcp(0, 0, LOCKDOWND_PORT, port, 0, 0, TCP_SYN | TCP_ACK, &[]))]);
            let mut seq = 1;
            for (index, (key, value)) in [("Error", error), ("SessionID", "known-session")].into_iter().enumerate() {
                let response: plist::Dictionary = [(key.to_owned(), plist::Value::String(value.to_owned()))].into_iter().collect();
                let mut payload = vec![0; 4];
                plist::Value::Dictionary(response).to_writer_xml(&mut payload).unwrap();
                let len = (payload.len() - 4) as u32;
                payload[..4].copy_from_slice(&len.to_be_bytes());
                reads.push_back(Some(build_mux_tcp(index as u16 + 1, 0, LOCKDOWND_PORT, port, seq, 0, TCP_ACK, &payload)));
                seq += payload.len() as u32;
            }
            drop(reads);
            let records = ["old", "accepted"].map(|host_id| LockdownRecord {
                host_id: host_id.to_owned(), system_buid: "test-system".to_owned(), client_key: None,
            });
            let mut stream = ImuxTcpStream::new(&io).unwrap();
            stream.connect(port).unwrap();
            let result = start_with_known_records(stream, "trusted-host-test", &records);
            if accepts_second {
                let (_session, record) = result.unwrap();
                assert_eq!(record.host_id, "accepted");
            } else {
                assert!(result.is_err());
            }
            let writes = io.writes.borrow();
            let requests: Vec<_> = writes.iter().skip(2).filter(|packet| packet.len() > 40).collect();
            assert_eq!(requests.len(), if accepts_second { 2 } else { 1 });
        }
    }

    #[test]
    fn screen_capture_preflight_reuses_mux_and_keeps_final_session_open() {
        let io = MockMuxIo::default();
        let mut reads = io.reads.borrow_mut();
        reads.extend([None, Some(MUX_VERSION.to_vec())]);
        let mut mux_seq = 0;
        let mut queue_packet = |port, seq, flags, payload: &[u8]| {
            reads.push_back(Some(build_mux_tcp(mux_seq, 0, LOCKDOWND_PORT, port, seq, 0, flags, payload)));
            mux_seq += 1;
        };
        let start_session = &[("SessionID", "test-session")];
        let type_reply = &[("Type", "com.apple.mobile.lockdown")];
        let empty = &[][..];
        for (port, responses) in [
            (1, &[&type_reply[..], &start_session[..], empty][..]),
            (2, &[empty; 5][..]),
            (3, &[&start_session[..]][..]),
        ] {
            queue_packet(port, 0, TCP_SYN | TCP_ACK, &[]);
            let mut seq = 1;
            for fields in responses {
                let response = fields.iter().map(|&(key, value)| (key.to_owned(), plist::Value::String(value.into()))).collect();
                let mut payload = vec![0; 4];
                plist::Value::Dictionary(response).to_writer_xml(&mut payload).unwrap();
                let len = (payload.len() - 4) as u32;
                payload[..4].copy_from_slice(&len.to_be_bytes());
                queue_packet(port, seq, TCP_ACK, &payload);
                seq += payload.len() as u32;
            }
        }
        drop(reads);
        let record = LockdownRecord {
            host_id: "test-host".into(),
            system_buid: "test-system".into(),
            client_key: None,
        };

        let stream = ImuxTcpStream::new(&io).unwrap();
        let session = run_screen_capture_preflight(stream, &[record]).unwrap();
        assert_eq!(session.label, "iOSScreenCaptureAssistant");
        {
            let writes = io.writes.borrow();
            assert_eq!(writes[0], MUX_VERSION);
            assert_eq!(writes[1], MUX_SETUP);
            let mut requests = Vec::new();
            let mut connects = Vec::new();
            let mut resets = Vec::new();
            for (index, packet) in writes[2..].iter().enumerate() {
                assert_eq!(u16::from_be_bytes(packet[12..14].try_into().unwrap()), index as u16 + 1);
                let port = u16::from_be_bytes(packet[16..18].try_into().unwrap());
                match packet[29] {
                    TCP_SYN => connects.push(port),
                    TCP_RST => resets.push(port),
                    TCP_ACK if packet.len() > 40 => {
                        let request = plist::Value::from_reader_xml(&packet[40..]).unwrap().into_dictionary().unwrap();
                        let name = request["Request"].as_string().unwrap();
                        let field = request.get("Key").and_then(plist::Value::as_string);
                        requests.push((port, field.unwrap_or(name).to_owned()));
                    }
                    _ => {}
                }
            }
            assert_eq!(connects, [1, 2, 3]);
            assert_eq!(resets, [1, 2]);
            assert_eq!(requests, [
                (1, "QueryType"), (1, "StartSession"), (1, "StopSession"),
                (2, "WiFiAddress"), (2, "DeviceName"), (2, "DeviceClass"),
                (2, "ProductType"), (2, "ProductVersion"), (3, "StartSession"),
            ].map(|(port, request)| (port, request.to_owned())));
        }

        drop(session);
        assert_eq!(io.writes.borrow().last().unwrap()[29], TCP_FIN | TCP_ACK);
    }
}
