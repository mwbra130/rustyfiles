//! A cloud address is kept in the navigation history, but is never a Windows file name.
use std::path::{Path, PathBuf};

const PREFIX: &str = "rclone:";

/// Reserve malformed addresses too, so they cannot fall through to a command or a disk probe.
pub fn is_cloud(path: &Path) -> bool {
    path.as_os_str().as_encoded_bytes().get(..PREFIX.len()).is_some_and(|s| s.eq_ignore_ascii_case(PREFIX.as_bytes()))
}

/// rclone treats a single ASCII letter before the colon as a Windows drive.
pub fn drive_letter(name: &str) -> bool {
    name.len() == 1 && name.as_bytes()[0].is_ascii_alphabetic()
}

pub fn remote_usable(name: &str) -> bool {
    !name.is_empty() && !drive_letter(name)
        && !name.starts_with(['-', ' ']) && !name.ends_with(' ')
        && name.chars().all(|c| c.is_alphanumeric() || "_-.+@ ".contains(c))
}

pub fn valid_leaf(name: &str) -> bool {
    !matches!(name, "" | "." | "..") && !name.contains(['/', '\\']) && !name.chars().any(char::is_control)
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CloudPath {
    remote: String,
    path: String,
}

impl CloudPath {
    pub fn root(name: &str) -> Option<Self> {
        remote_usable(name).then(|| Self { remote: name.into(), path: String::new() })
    }

    pub fn parse(address: &Path) -> Option<Self> {
        if !is_cloud(address) {
            return None;
        }
        let (name, rest) = address.to_str()?[PREFIX.len()..].split_once(':')?;
        let mut folder = Self::root(name)?;
        for part in rest.split(['/', '\\']).filter(|s| !s.is_empty()) {
            folder.push(part)?;
        }
        Some(folder)
    }

    pub fn address(&self) -> PathBuf {
        format!("{PREFIX}{}:{}", self.remote, self.path).into()
    }

    pub fn remote(&self) -> &str { &self.remote }
    pub fn path(&self) -> &str { &self.path }

    pub fn name(&self) -> &str {
        if self.path.is_empty() { &self.remote } else { self.path.rsplit('/').next().unwrap() }
    }

    pub fn parent(&self) -> Option<Self> {
        if self.path.is_empty() {
            return None;
        }
        let path = self.path.rsplit_once('/').map_or("", |(p, _)| p);
        Some(Self { remote: self.remote.clone(), path: path.into() })
    }

    fn push(&mut self, name: &str) -> Option<()> {
        if !valid_leaf(name) {
            return None;
        }
        if !self.path.is_empty() {
            self.path.push('/');
        }
        self.path.push_str(name);
        Some(())
    }

    pub fn child(&self, name: &str) -> Option<Self> {
        let mut child = self.clone();
        child.push(name)?;
        Some(child)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drive_letters_are_never_accounts() {
        for name in ["a", "Z", "", "-bad", " bad", "bad ", "a,b=1", "a/b", "a:b", "a\nb"] {
            assert!(!remote_usable(name));
            assert!(CloudPath::root(name).is_none());
        }
        for name in ["ab", "1", "İ", "Work @ A+1.2_3-4"] {
            assert!(remote_usable(name));
        }
    }

    #[test]
    fn round_trip_and_up_keep_the_account() {
        let path = CloudPath::parse(Path::new(r"RCLONE:Work:\Photos//İzmir\")).unwrap();
        assert_eq!(path.address(), PathBuf::from("rclone:Work:Photos/İzmir"));
        let photos = path.parent().unwrap();
        assert_eq!(photos.child("İzmir"), Some(path));
        let root = photos.parent().unwrap();
        assert_eq!(root.address(), PathBuf::from("rclone:Work:"));
        assert_eq!(root.name(), "Work");
        assert_eq!(root.child("Photos"), Some(photos));
        assert_eq!(root.parent(), None);
        for bad in ["", ".", "..", "a/b", "a\\b", "\0"] {
            assert!(root.child(bad).is_none());
        }
    }

    #[test]
    fn malformed_addresses_are_reserved_but_never_opened() {
        for bad in ["rclone:", "rclone:work", "rclone::local:C:/", "Rclone:C:foo", "rclone:work,foo=x:",
            "rclone:work:a/../b", "rclone:work:./x", "rclone:work:a\nb"] {
            assert!(is_cloud(Path::new(bad)));
            assert!(CloudPath::parse(Path::new(bad)).is_none());
        }
        assert!(!is_cloud(Path::new("C:/rclone:work:")));
    }
}
