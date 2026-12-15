//! SOAP envelope building and response decoding.

use super::{
    error::VimError,
    xml::{Node, XmlError},
};

/// Escapes text for use in element content.
pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(c),
        }
    }
    out
}

/// Wraps a request body element in a SOAP envelope.
pub fn envelope(body: &str) -> String {
    format!(
        concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<soapenv:Envelope xmlns:soapenv="http://schemas.xmlsoap.org/soap/envelope/" "#,
            r#"xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance" "#,
            r#"xmlns:xsd="http://www.w3.org/2001/XMLSchema">"#,
            "<soapenv:Body>{}</soapenv:Body></soapenv:Envelope>"
        ),
        body
    )
}

/// Returns the first element inside `Body`, or the decoded fault.
pub fn parse_response(xml: &str) -> Result<Node, VimError> {
    let root = Node::parse(xml)?;
    let body = root
        .child("Body")
        .ok_or_else(|| VimError::Protocol("response has no SOAP body".to_owned()))?;
    let first = body
        .children
        .first()
        .ok_or_else(|| VimError::Protocol("empty SOAP body".to_owned()))?;
    if first.name == "Fault" {
        let kind = first
            .child("detail")
            .and_then(|d| d.children.first())
            .map_or_else(
                || first.child_text("faultcode").unwrap_or("Fault").to_owned(),
                |f| f.schema_type().unwrap_or(f.name.as_str()).to_owned(),
            );
        let message = first
            .child_text("faultstring")
            .unwrap_or_default()
            .to_owned();
        return Err(VimError::Fault { kind, message });
    }
    Ok(first.clone())
}

impl From<std::str::Utf8Error> for VimError {
    fn from(err: std::str::Utf8Error) -> Self {
        Self::Xml(XmlError::Malformed(err.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_markup_characters() {
        assert_eq!(escape(r#"a&b<c>"d'"#), "a&amp;b&lt;c&gt;&quot;d&apos;");
        assert_eq!(escape("plain"), "plain");
    }

    #[test]
    fn envelope_wraps_body_and_roundtrips_through_the_parser() {
        let xml = envelope("<Ping xmlns=\"urn:vim25\"/>");
        let root = Node::parse(&xml).unwrap();
        assert_eq!(
            root.path(&["Body", "Ping"]).map(|n| n.name.as_str()),
            Some("Ping")
        );
    }

    #[test]
    fn decodes_not_authenticated_fault_from_recorded_response() {
        let err =
            parse_response(include_str!("../../tests/fixtures/fault_unauth.xml")).unwrap_err();
        assert!(err.is_not_authenticated(), "{err}");
    }

    #[test]
    fn fault_falls_back_to_element_name_and_faultcode() {
        let named = r#"<e:Envelope xmlns:e="x"><e:Body><e:Fault><faultstring>bad</faultstring><detail><InvalidLoginFault/></detail></e:Fault></e:Body></e:Envelope>"#;
        let err = parse_response(named).unwrap_err();
        assert!(
            matches!(&err, VimError::Fault { kind, message } if kind == "InvalidLoginFault" && message == "bad")
        );
        let bare = r#"<e:Envelope xmlns:e="x"><e:Body><e:Fault><faultcode>Server</faultcode></e:Fault></e:Body></e:Envelope>"#;
        let err = parse_response(bare).unwrap_err();
        assert!(matches!(&err, VimError::Fault { kind, .. } if kind == "Server"));
    }

    #[test]
    fn returns_response_element() {
        let r = parse_response(include_str!("../../tests/fixtures/login.xml")).unwrap();
        assert_eq!(r.name, "LoginResponse");
    }

    #[test]
    fn rejects_documents_without_body() {
        assert!(matches!(parse_response("<a/>"), Err(VimError::Protocol(_))));
        let empty = r#"<e:Envelope xmlns:e="x"><e:Body/></e:Envelope>"#;
        assert!(matches!(parse_response(empty), Err(VimError::Protocol(_))));
        assert!(matches!(parse_response("not xml <"), Err(VimError::Xml(_))));
    }

    #[test]
    fn utf8_errors_become_xml_errors() {
        let bytes = vec![0xff_u8, 0xfe];
        let err = std::str::from_utf8(&bytes)
            .map_err(VimError::from)
            .unwrap_err();
        assert!(matches!(err, VimError::Xml(_)));
    }
}
