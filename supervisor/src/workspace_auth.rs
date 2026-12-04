use std::io;

pub fn validate(password: &str) -> Result<(), &'static str> {
    if !(8..=128).contains(&password.chars().count()) {
        return Err("访问密码须为 8 到 128 个字符");
    }
    if !password
        .bytes()
        .all(|byte| byte.is_ascii_graphic() || byte == b' ')
    {
        return Err("访问密码只能包含可见 ASCII 字符和空格");
    }
    Ok(())
}

pub fn matches(expected: &str, actual: &str) -> bool {
    let expected = expected.as_bytes();
    let actual = actual.as_bytes();
    let mut difference = expected.len() ^ actual.len();
    for index in 0..expected.len().max(actual.len()) {
        let left = expected.get(index).copied().unwrap_or(0);
        let right = actual.get(index).copied().unwrap_or(0);
        difference |= usize::from(left ^ right);
    }
    difference == 0
}

pub fn generate() -> io::Result<String> {
    let mut bytes = [0_u8; 32];
    let mut offset = 0;
    while offset < bytes.len() {
        let written = unsafe {
            libc::getrandom(bytes[offset..].as_mut_ptr().cast(), bytes.len() - offset, 0)
        };
        if written < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        if written == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "secure random source returned no data",
            ));
        }
        offset += written as usize;
    }
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_password_validation_has_clear_boundaries() {
        assert!(validate("correct horse").is_ok());
        assert!(validate("这是八个字符密码").is_err());
        assert!(validate("short").is_err());
        assert!(validate("contains\nnewline").is_err());
        assert!(validate(&"x".repeat(129)).is_err());
    }

    #[test]
    fn password_comparison_accepts_only_the_configured_secret() {
        assert!(matches("correct horse", "correct horse"));
        assert!(!matches("correct horse", "correct hors"));
        assert!(!matches("correct horse", "correct horse!"));
        assert!(!matches("correct horse", ""));
    }

    #[test]
    fn generated_passwords_are_unique_and_cryptographically_shaped() {
        let first = generate().expect("first generated password");
        let second = generate().expect("second generated password");
        assert_eq!(first.len(), 64);
        assert!(first.bytes().all(|byte| byte.is_ascii_hexdigit()));
        assert_ne!(first, second);
        assert!(validate(&first).is_ok());
    }
}
