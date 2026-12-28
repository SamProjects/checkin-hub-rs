//! Version 1: magic, random 32-byte salt, 7-byte STREAM nonce, then
//! authenticated 64 KiB records and one mandatory short final record.
use aes_gcm::{
    aead::stream::{DecryptorBE32, EncryptorBE32},
    Aes256Gcm,
};
use rand::{rngs::OsRng, RngCore};
use ring::pbkdf2;
use std::{
    io::{self, Cursor, Read, Write},
    num::NonZeroU32,
};
use zeroize::Zeroizing;

pub(super) const MAGIC: &[u8] = b"SICHEN01";
const BLOCK: usize = 65536;
const TAG: usize = 16;

fn derive(password: &str, salt: &[u8; 32]) -> Zeroizing<[u8; 32]> {
    let mut key = Zeroizing::new([0; 32]);
    pbkdf2::derive(
        pbkdf2::PBKDF2_HMAC_SHA256,
        NonZeroU32::new(600_000).unwrap(),
        salt,
        password.as_bytes(),
        &mut *key,
    );
    key
}

fn invalid(_: aes_gcm::Error) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "备份密码错误或文件损坏")
}

pub(super) fn seal(mut input: impl Read, mut output: impl Write, password: &str) -> io::Result<()> {
    let mut salt = [0; 32];
    let mut nonce = [0; 7];
    OsRng.fill_bytes(&mut salt);
    OsRng.fill_bytes(&mut nonce);
    output.write_all(MAGIC)?;
    output.write_all(&salt)?;
    output.write_all(&nonce)?;
    let key = derive(password, &salt);
    let mut cipher = EncryptorBE32::<Aes256Gcm>::new((&*key).into(), (&nonce).into());
    let mut buf = Vec::with_capacity(BLOCK + TAG);
    loop {
        buf.clear();
        input.by_ref().take(BLOCK as u64).read_to_end(&mut buf)?;
        if buf.len() < BLOCK {
            cipher
                .encrypt_last_in_place(MAGIC, &mut buf)
                .map_err(invalid)?;
            return output.write_all(&buf);
        }
        cipher
            .encrypt_next_in_place(MAGIC, &mut buf)
            .map_err(invalid)?;
        output.write_all(&buf)?;
    }
}

pub(super) struct Reader<R> {
    source: R,
    cipher: Option<DecryptorBE32<Aes256Gcm>>,
    block: Cursor<Vec<u8>>,
}

impl<R: Read> Reader<R> {
    pub(super) fn open(mut source: R, password: &str) -> io::Result<Self> {
        let mut magic = [0; 8];
        source.read_exact(&mut magic)?;
        if magic != MAGIC {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut salt = [0; 32];
        let mut nonce = [0; 7];
        source.read_exact(&mut salt)?;
        source.read_exact(&mut nonce)?;
        let key = derive(password, &salt);
        let cipher = DecryptorBE32::<Aes256Gcm>::new((&*key).into(), (&nonce).into());
        Ok(Self {
            source,
            cipher: Some(cipher),
            block: Cursor::new(Vec::with_capacity(BLOCK + TAG)),
        })
    }
}
impl<R: Read> Read for Reader<R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        if self.block.position() == self.block.get_ref().len() as u64 {
            let Some(mut cipher) = self.cipher.take() else {
                return Ok(0);
            };
            let mut block = std::mem::take(self.block.get_mut());
            block.clear();
            self.source
                .by_ref()
                .take((BLOCK + TAG) as u64)
                .read_to_end(&mut block)?;
            if block.len() == BLOCK + TAG {
                cipher
                    .decrypt_next_in_place(MAGIC, &mut block)
                    .map_err(invalid)?;
                self.cipher = Some(cipher);
            } else {
                cipher
                    .decrypt_last_in_place(MAGIC, &mut block)
                    .map_err(invalid)?;
            }
            self.block = Cursor::new(block);
        }
        self.block.read(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_blocks_require_authenticated_end() {
        let input = vec![42; BLOCK * 2];
        let mut data = Vec::new();
        seal(&input[..], &mut data, "fixture password").unwrap();
        let read = |bytes: &[u8]| {
            let mut output = Vec::new();
            Reader::open(bytes, "fixture password")?.read_to_end(&mut output)?;
            Ok::<_, io::Error>(output)
        };
        assert_eq!(read(&data).unwrap(), input);
        assert!(read(&data[..data.len() - TAG]).is_err());
        data[100] ^= 1;
        assert!(read(&data).is_err());
    }
}
