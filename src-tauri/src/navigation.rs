use url::Url;

pub const ENTE_URL: &str = "https://auth.ente.com/";

#[derive(Debug, PartialEq, Eq)]
pub enum Destination {
    Embedded,
    Browser(Url),
    Blocked,
}

pub fn classify(uri: &str, user_initiated: bool, redirected: bool) -> Destination {
    let Ok(url) = Url::parse(uri) else {
        return Destination::Blocked;
    };

    if url.scheme() != "https"
        || url.port_or_known_default() != Some(443)
        || !url.username().is_empty()
        || url.password().is_some()
        || url.host_str().is_none()
    {
        return Destination::Blocked;
    }

    match url.host_str() {
        Some("auth.ente.com" | "accounts.ente.com" | "accounts.ente.io") => Destination::Embedded,
        _ if user_initiated && !redirected => Destination::Browser(url),
        _ => Destination::Blocked,
    }
}

pub fn allowed_frame(uri: &str) -> bool {
    matches!(uri, "about:blank" | "about:srcdoc")
        || classify(uri, false, true) == Destination::Embedded
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_ente_and_account_redirects_embedded() {
        for uri in [
            ENTE_URL,
            "https://AUTH.ENTE.COM:443/login",
            "https://accounts.ente.com/passkeys",
            "https://accounts.ente.io/",
        ] {
            assert_eq!(classify(uri, false, true), Destination::Embedded);
        }
    }

    #[test]
    fn sends_only_direct_external_https_links_to_the_browser() {
        for uri in [
            "https://auth.ente.com.example.org/",
            "https://example.org/",
            "https://auth.ente.com./",
            "https://api.ente.io/",
        ] {
            assert!(matches!(
                classify(uri, true, false),
                Destination::Browser(_)
            ));
            assert_eq!(classify(uri, false, false), Destination::Blocked);
            assert_eq!(classify(uri, true, true), Destination::Blocked);
        }
    }

    #[test]
    fn rejects_untrusted_schemes_ports_and_credentials() {
        for uri in [
            "http://auth.ente.com/",
            "https://auth.ente.com:444/",
            "https://user@auth.ente.com/",
            "https://auth.ente.com@example.org/",
            "file:///C:/data.txt",
            "javascript:alert(1)",
            "tauri://localhost/",
            "//auth.ente.com/",
        ] {
            assert_eq!(classify(uri, true, false), Destination::Blocked);
        }
    }

    #[test]
    fn frames_allow_only_trusted_origins_or_inherited_blank_documents() {
        for uri in [
            "about:blank",
            "about:srcdoc",
            ENTE_URL,
            "https://accounts.ente.com/",
        ] {
            assert!(allowed_frame(uri));
        }
        for uri in [
            "https://example.org/",
            "http://tauri.localhost/settings.html",
            "file:///C:/example.html",
        ] {
            assert!(!allowed_frame(uri));
        }
    }
}
