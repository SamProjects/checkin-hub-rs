use anyhow::Result;
use serde::{Deserialize, Deserializer};
use std::{io, num::NonZeroU16, path::Path};

pub const fn default_port() -> u16 {
    5700
}

pub fn deserialize_port<'de, D>(deserializer: D) -> Result<u16, D::Error>
where
    D: Deserializer<'de>,
{
    NonZeroU16::deserialize(deserializer).map(NonZeroU16::get)
}

pub fn configured_port(path: &Path) -> Result<u16> {
    #[derive(Default, Deserialize)]
    struct Config {
        #[serde(default)]
        global: Global,
    }

    #[derive(Deserialize)]
    struct Global {
        #[serde(default = "default_port", deserialize_with = "deserialize_port")]
        port: u16,
    }

    impl Default for Global {
        fn default() -> Self {
            Self {
                port: default_port(),
            }
        }
    }

    let source = match std::fs::read_to_string(path) {
        Ok(source) => source,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(default_port()),
        Err(error) => return Err(error.into()),
    };
    let config: Config = toml::from_str(&source)
        .map_err(|_| anyhow::anyhow!("TOML 配置无效，global.port 须为 1 到 65535 的整数"))?;
    Ok(config.global.port)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_legacy_ports_and_rejects_invalid_values() -> Result<()> {
        let path = std::env::temp_dir().join(format!("checkin-port-{}", rand::random::<u64>()));
        assert_eq!(configured_port(&path)?, 5700);
        let result = (|| {
            for (source, expected) in [
                ("", 5700),
                ("[global]\ntimezone='Asia/Shanghai'", 5700),
                ("[global]\nport=5701", 5701),
                ("[global]\nport=1", 1),
                ("[global]\nport=65535", 65535),
            ] {
                std::fs::write(&path, source)?;
                assert_eq!(configured_port(&path)?, expected);
            }
            for value in ["0", "65536", "-1", "'do-not-report-this-value'"] {
                std::fs::write(&path, format!("[global]\nport={value}"))?;
                let error = configured_port(&path).unwrap_err();
                assert!(!format!("{error:#}").contains("do-not-report-this-value"));
            }
            Ok(())
        })();
        std::fs::remove_file(path)?;
        result
    }
}
