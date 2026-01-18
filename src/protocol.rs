use rand::RngCore;

pub const PREFACE_LEN: usize = 22;

const MAGIC: &[u8; 4] = b"SDPX";
const VERSION_V1: u8 = 0x01;

#[derive(Debug, Copy, Clone, Eq, PartialEq, Hash)]
pub struct ConnId(pub [u8; 16]);

impl ConnId {
    pub fn random() -> Self {
        let mut id = [0u8; 16];
        rand::rngs::OsRng.fill_bytes(&mut id);
        Self(id)
    }
}

#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub enum Role {
    Upload,
    Download,
}

impl Role {
    fn to_byte(self) -> u8 {
        match self {
            Role::Upload => 0x01,
            Role::Download => 0x02,
        }
    }

    fn from_byte(b: u8) -> Option<Self> {
        match b {
            0x01 => Some(Role::Upload),
            0x02 => Some(Role::Download),
            _ => None,
        }
    }
}

#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub struct Preface {
    pub role: Role,
    pub conn_id: ConnId,
}

impl Preface {
    pub fn encode(&self) -> [u8; PREFACE_LEN] {
        let mut out = [0u8; PREFACE_LEN];
        out[..4].copy_from_slice(MAGIC);
        out[4] = VERSION_V1;
        out[5] = self.role.to_byte();
        out[6..22].copy_from_slice(&self.conn_id.0);
        out
    }

    pub fn decode(buf: &[u8; PREFACE_LEN]) -> Result<Self, DecodeError> {
        if &buf[..4] != MAGIC {
            return Err(DecodeError::BadMagic);
        }
        if buf[4] != VERSION_V1 {
            return Err(DecodeError::BadVersion(buf[4]));
        }
        let role = Role::from_byte(buf[5]).ok_or(DecodeError::BadRole(buf[5]))?;
        let mut conn_id = [0u8; 16];
        conn_id.copy_from_slice(&buf[6..22]);
        Ok(Self {
            role,
            conn_id: ConnId(conn_id),
        })
    }
}

#[derive(Debug)]
pub enum DecodeError {
    BadMagic,
    BadVersion(u8),
    BadRole(u8),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preface_roundtrip() {
        let p = Preface {
            role: Role::Upload,
            conn_id: ConnId([7u8; 16]),
        };
        let enc = p.encode();
        let dec = Preface::decode(&enc).unwrap();
        assert_eq!(p.role, dec.role);
        assert_eq!(p.conn_id.0, dec.conn_id.0);
    }

    #[test]
    fn preface_rejects_bad_magic() {
        let mut buf = [0u8; PREFACE_LEN];
        buf[..4].copy_from_slice(b"NOPE");
        buf[4] = VERSION_V1;
        buf[5] = 0x01;
        assert!(matches!(Preface::decode(&buf), Err(DecodeError::BadMagic)));
    }
}
