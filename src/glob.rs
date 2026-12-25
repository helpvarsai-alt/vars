//! Tiny glob matcher used by the ignore and secret lists.
//!
//! `*` does not cross `/`, `**` does, `?` matches one non-`/` byte.
//! A pattern without `/` is matched against the file name only.

pub fn glob_match(pattern: &str, text: &str) -> bool {
    glob_bytes(pattern.as_bytes(), text.as_bytes())
}

fn glob_bytes(p: &[u8], t: &[u8]) -> bool {
    if p.is_empty() {
        return t.is_empty();
    }
    match p[0] {
        b'*' => {
            if p.len() > 1 && p[1] == b'*' {
                let rest = &p[2..];
                if glob_bytes(rest, t) {
                    return true;
                }
                if rest.first() == Some(&b'/') {
                    // `**/x` also matches `x` at the top level.
                    if glob_bytes(&rest[1..], t) {
                        return true;
                    }
                }
                for i in 0..=t.len() {
                    if glob_bytes(rest, &t[i..]) {
                        return true;
                    }
                }
                false
            } else {
                let rest = &p[1..];
                for i in 0..=t.len() {
                    if glob_bytes(rest, &t[i..]) {
                        return true;
                    }
                    if i < t.len() && t[i] == b'/' {
                        break;
                    }
                }
                false
            }
        }
        b'?' => !t.is_empty() && t[0] != b'/' && glob_bytes(&p[1..], &t[1..]),
        c => !t.is_empty() && t[0] == c && glob_bytes(&p[1..], &t[1..]),
    }
}

/// Match a pattern against a relative path and its base name.
pub fn matches(patterns: &[String], rel: &str, name: &str) -> bool {
    patterns.iter().any(|p| {
        if p.contains('/') {
            glob_match(p, rel)
        } else {
            glob_match(p, name)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn star_does_not_cross_slash() {
        assert!(glob_match("*.pem", "key.pem"));
        assert!(!glob_match("*.pem", "dir/key.pem"));
        assert!(glob_match("**/*.pem", "a/b/key.pem"));
        assert!(glob_match("**/*.pem", "key.pem"));
    }

    #[test]
    fn env_patterns() {
        assert!(glob_match(".env", ".env"));
        assert!(glob_match(".env.*", ".env.local"));
        assert!(glob_match("id_rsa*", "id_rsa"));
        assert!(glob_match("id_rsa*", "id_rsa.pub"));
        assert!(glob_match("credentials*", "credentials.json"));
        assert!(!glob_match("credentials*", "my_credentials.json"));
    }

    #[test]
    fn path_patterns() {
        let patterns = vec!["build".to_string(), "src/gen/**".to_string()];
        assert!(matches(&patterns, "a/build", "build"));
        assert!(matches(&patterns, "src/gen/x.rs", "x.rs"));
        assert!(!matches(&patterns, "src/other/x.rs", "x.rs"));
    }

    #[test]
    fn question_mark() {
        assert!(glob_match("a?c", "abc"));
        assert!(!glob_match("a?c", "a/c"));
    }
}
