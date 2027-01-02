//! The devices this one trusts: paired once (both sides confirmed the same code), then known by their certificate's fingerprint.
//! Kept as a small JSON file in the state folder.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

const FILE: &str = "trusted.json";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustedDevice {
    pub id: String,
    pub name: String,
    pub fingerprint: String,
    /// The last speed measured with it, or of the last transfer with it (bytes a second; 0: none yet).
    #[serde(default)]
    pub speed_bps: u64,
    /// `speed_bps` came from a speed test (else from a transfer).
    #[serde(default)]
    pub speed_measured: bool,
}

pub struct TrustStore {
    path: PathBuf,
    devices: Vec<TrustedDevice>,
    /// The file is there and could not be read: it is not written over, or every pairing in it would be gone.
    unread: bool,
}

impl TrustStore {
    pub fn load(dir: &Path) -> TrustStore {
        let path = dir.join(FILE);
        let (mut devices, mut unread) = (Vec::new(), false);
        match std::fs::read(&path) {
            Ok(b) => match serde_json::from_slice(&b) {
                Ok(d) => devices = d,
                Err(e) => {
                    // (kept beside the new one: a file of pairings is not thrown away because something damaged it)
                    log::warn!("nearby: {} is damaged ({e}); kept as {FILE}.damaged", path.display());
                    unread = std::fs::rename(&path, dir.join(format!("{FILE}.damaged"))).is_err();
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                log::warn!("nearby: cannot read {}: {e}", path.display());
                unread = true;
            }
        }
        TrustStore { path, devices, unread }
    }

    pub fn devices(&self) -> &[TrustedDevice] {
        &self.devices
    }

    /// Whether a peer that proved this fingerprint is trusted.
    pub fn trusts(&self, fingerprint: &str) -> bool {
        self.devices.iter().any(|d| d.fingerprint == fingerprint)
    }

    pub fn is_trusted_id(&self, id: &str) -> bool {
        self.devices.iter().any(|d| d.id == id)
    }

    /// Adds (or renames) a device and writes the file. When the write fails the device is not kept either: a pairing
    /// that looks trusted for the session and is gone next launch is worse than one refused now.
    pub fn add(&mut self, device: TrustedDevice) -> std::io::Result<()> {
        let mut devices: Vec<TrustedDevice> = self.devices.iter().filter(|d| d.fingerprint != device.fingerprint).cloned().collect();
        devices.push(device);
        self.save(&devices)?;
        self.devices = devices;
        Ok(())
    }

    /// Keeps the speed seen with a trusted device. Nothing for a device that is not trusted.
    pub fn set_speed(&mut self, id: &str, bps: u64, measured: bool) -> std::io::Result<()> {
        let Some(at) = self.devices.iter().position(|d| d.id == id) else { return Ok(()) };
        if self.devices[at].speed_bps == bps && self.devices[at].speed_measured == measured {
            return Ok(());
        }
        let mut devices = self.devices.clone();
        devices[at].speed_bps = bps;
        devices[at].speed_measured = measured;
        self.save(&devices)?;
        self.devices = devices;
        Ok(())
    }

    /// Forgets a device by id. False when it was not there.
    pub fn remove(&mut self, id: &str) -> std::io::Result<bool> {
        let devices: Vec<TrustedDevice> = self.devices.iter().filter(|d| d.id != id).cloned().collect();
        if devices.len() == self.devices.len() {
            return Ok(false);
        }
        self.save(&devices)?;
        self.devices = devices;
        Ok(true)
    }

    fn save(&self, devices: &[TrustedDevice]) -> std::io::Result<()> {
        if self.unread {
            return Err(std::io::Error::other(format!("{} could not be read, so it is not replaced", self.path.display())));
        }
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(devices)?)?;
        std::fs::rename(&tmp, &self.path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_damaged_file_is_kept_aside_and_an_unreadable_one_is_not_replaced() {
        let device = || TrustedDevice { id: "a1".into(), name: "Desk".into(), fingerprint: "ff".into(), ..Default::default() };
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(FILE), b"[{\"id\":").unwrap();
        TrustStore::load(dir.path()).add(device()).unwrap();
        assert_eq!(std::fs::read(dir.path().join("trusted.json.damaged")).unwrap(), b"[{\"id\":");
        assert!(TrustStore::load(dir.path()).trusts("ff"));

        // (a folder in the file's place: there, and not readable as a file)
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join(FILE)).unwrap();
        assert!(TrustStore::load(dir.path()).add(device()).is_err());
        assert!(dir.path().join(FILE).is_dir());
    }

    #[test]
    fn a_pairing_that_cannot_be_saved_is_not_kept() {
        // (a folder in the file's place: the save fails, and memory must match the file, not the attempt)
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join(FILE)).unwrap();
        let device = TrustedDevice { id: "a1".into(), name: "Desk".into(), fingerprint: "ff".into(), ..Default::default() };
        let mut s = TrustStore { path: dir.path().join(FILE), devices: vec![device.clone()], unread: false };
        assert!(s.add(TrustedDevice { id: "b2".into(), name: "Laptop".into(), fingerprint: "ee".into(), ..Default::default() }).is_err());
        assert_eq!(s.devices(), [device.clone()], "the unsaved pairing is not trusted for the session");
        assert!(s.remove("a1").is_err());
        assert_eq!(s.devices(), [device], "the unsaved forgetting does not forget until restart either");
        assert!(s.set_speed("a1", 0, false).is_ok(), "an unchanged speed needs no save");
        assert!(s.set_speed("a1", 100, true).is_err());
        assert_eq!(s.devices()[0].speed_bps, 0, "the unsaved speed is not kept");
    }

    #[test]
    fn trusted_devices_are_kept_and_forgotten() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = TrustStore::load(dir.path());
        s.add(TrustedDevice { id: "a1".into(), name: "Desk".into(), fingerprint: "ff".into(), ..Default::default() }).unwrap();
        let s2 = TrustStore::load(dir.path());
        assert!(s2.trusts("ff") && s2.is_trusted_id("a1"));
        assert!(s.remove("a1").unwrap());
        assert!(!TrustStore::load(dir.path()).trusts("ff"));
    }
}
