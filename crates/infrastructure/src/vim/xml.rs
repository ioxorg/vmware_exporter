//! Minimal owned XML tree for SOAP responses.
//!
//! vCenter writes `xsi:type`, the vcsim simulator writes `_XMLSchema-instance:type`, so elements are
//! matched by local name and attributes by their local part too.

use quick_xml::{Reader, events::Event};

#[derive(Debug, thiserror::Error)]
pub enum XmlError {
    #[error("malformed XML: {0}")]
    Malformed(String),
    #[error("document has no root element")]
    Empty,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Node {
    /// Element name without namespace prefix.
    pub name: String,
    /// Attributes as `(raw name, value)`, `xmlns*` declarations omitted.
    pub attrs: Vec<(String, String)>,
    pub text: String,
    pub children: Vec<Node>,
}

fn local(name: &str) -> &str {
    name.rsplit_once(':').map_or(name, |(_, l)| l)
}

impl Node {
    /// Parses a document and returns its root element.
    pub fn parse(xml: &str) -> Result<Self, XmlError> {
        let mut reader = Reader::from_str(xml);
        let mut stack: Vec<Node> = Vec::new();
        let mut root: Option<Node> = None;
        loop {
            let event = reader
                .read_event()
                .map_err(|e| XmlError::Malformed(e.to_string()))?;
            match event {
                Event::Start(e) => stack.push(Self::from_start(&e)?),
                Event::Empty(e) => {
                    let node = Self::from_start(&e)?;
                    Self::attach(&mut stack, &mut root, node);
                }
                Event::End(_) => {
                    let node = stack
                        .pop()
                        .ok_or_else(|| XmlError::Malformed("unbalanced end tag".into()))?;
                    Self::attach(&mut stack, &mut root, node);
                }
                Event::Text(t) => {
                    if let Some(top) = stack.last_mut() {
                        let text = t
                            .xml_content()
                            .map_err(|e| XmlError::Malformed(e.to_string()))?;
                        top.text.push_str(&text);
                    }
                }
                Event::GeneralRef(r) => {
                    if let Some(top) = stack.last_mut() {
                        let name = r.decode().map_err(|e| XmlError::Malformed(e.to_string()))?;
                        top.text.push_str(&resolve_entity(&name));
                    }
                }
                Event::CData(c) => {
                    if let Some(top) = stack.last_mut() {
                        let text = c.decode().map_err(|e| XmlError::Malformed(e.to_string()))?;
                        top.text.push_str(&text);
                    }
                }
                Event::Eof => break,
                _ => {}
            }
        }
        if !stack.is_empty() {
            return Err(XmlError::Malformed("unclosed element".into()));
        }
        root.ok_or(XmlError::Empty)
    }

    fn from_start(e: &quick_xml::events::BytesStart<'_>) -> Result<Self, XmlError> {
        let name = String::from_utf8_lossy(e.name().as_ref()).into_owned();
        let mut attrs = Vec::new();
        for attr in e.attributes() {
            let attr = attr.map_err(|err| XmlError::Malformed(err.to_string()))?;
            let key = String::from_utf8_lossy(attr.key.as_ref()).into_owned();
            if key == "xmlns" || key.starts_with("xmlns:") {
                continue;
            }
            let value = attr
                .unescape_value()
                .map_err(|err| XmlError::Malformed(err.to_string()))?
                .into_owned();
            attrs.push((key, value));
        }
        Ok(Self {
            name: local(&name).to_owned(),
            attrs,
            text: String::new(),
            children: Vec::new(),
        })
    }

    fn attach(stack: &mut [Node], root: &mut Option<Node>, node: Node) {
        match stack.last_mut() {
            Some(parent) => parent.children.push(node),
            None => *root = Some(node),
        }
    }

    pub fn child(&self, name: &str) -> Option<&Node> {
        self.children.iter().find(|c| c.name == name)
    }

    pub fn children_named<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Node> + 'a {
        self.children.iter().filter(move |c| c.name == name)
    }

    /// Follows a path of child names.
    pub fn path(&self, path: &[&str]) -> Option<&Node> {
        path.iter().try_fold(self, |n, name| n.child(name))
    }

    /// Trimmed text of a direct child.
    pub fn child_text(&self, name: &str) -> Option<&str> {
        self.child(name).map(|c| c.text.trim())
    }

    /// Value of an attribute by exact raw name.
    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }

    /// Local part of the schema type (`xsi:type="xsd:string"` -> `string`), whatever prefix is used.
    pub fn schema_type(&self) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k.rsplit_once(':').is_some_and(|(_, l)| l == "type"))
            .map(|(_, v)| local(v))
    }

    pub fn trimmed(&self) -> &str {
        self.text.trim()
    }
}

fn resolve_entity(name: &str) -> String {
    match name {
        "lt" => "<".to_owned(),
        "gt" => ">".to_owned(),
        "amp" => "&".to_owned(),
        "quot" => "\"".to_owned(),
        "apos" => "'".to_owned(),
        other => other
            .strip_prefix('#')
            .and_then(|n| {
                n.strip_prefix('x')
                    .map_or_else(|| n.parse().ok(), |h| u32::from_str_radix(h, 16).ok())
            })
            .and_then(char::from_u32)
            .map(String::from)
            .unwrap_or_default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_nested_elements_text_and_attributes() {
        let n = Node::parse(
            r#"<a:Root xmlns:a="u"><item id="1">x &amp; y</item><item id="2"/><e><![CDATA[<raw>]]></e></a:Root>"#,
        )
        .unwrap();
        assert_eq!(n.name, "Root");
        assert_eq!(n.children_named("item").count(), 2);
        let first = n.child("item").unwrap();
        assert_eq!(first.attr("id"), Some("1"));
        assert_eq!(first.trimmed(), "x & y");
        assert_eq!(n.child_text("e"), Some("<raw>"));
        assert!(n.attrs.is_empty(), "xmlns declarations are dropped");
    }

    #[test]
    fn resolves_numeric_character_references() {
        let n = Node::parse("<a>&#65;&#x42;&#xZZ;&unknown;</a>").unwrap();
        assert_eq!(n.text, "AB");
    }

    #[test]
    fn schema_type_matches_any_prefix() {
        let vcenter = Node::parse(r#"<val xsi:type="xsd:string">x</val>"#).unwrap();
        let vcsim = Node::parse(
            r#"<val type="HostSystem" _XMLSchema-instance:type="ManagedObjectReference">x</val>"#,
        )
        .unwrap();
        assert_eq!(vcenter.schema_type(), Some("string"));
        assert_eq!(vcsim.schema_type(), Some("ManagedObjectReference"));
        assert_eq!(vcsim.attr("type"), Some("HostSystem"));
        assert_eq!(Node::parse("<v/>").unwrap().schema_type(), None);
    }

    #[test]
    fn path_follows_children() {
        let n = Node::parse("<a><b><c>1</c></b></a>").unwrap();
        assert_eq!(n.path(&["b", "c"]).map(Node::trimmed), Some("1"));
        assert!(n.path(&["b", "x"]).is_none());
    }

    #[test]
    fn rejects_malformed_and_empty_documents() {
        assert!(matches!(
            Node::parse("<a><b></a>"),
            Err(XmlError::Malformed(_))
        ));
        assert!(matches!(Node::parse("<a>"), Err(XmlError::Malformed(_))));
        assert!(matches!(Node::parse(""), Err(XmlError::Empty)));
        assert!(matches!(Node::parse("</a>"), Err(XmlError::Malformed(_))));
    }

    #[test]
    fn parses_recorded_service_content() {
        let xml = include_str!("../../tests/fixtures/service_content.xml");
        let n = Node::parse(xml).unwrap();
        let rv = n
            .path(&["Body", "RetrieveServiceContentResponse", "returnval"])
            .unwrap();
        assert_eq!(rv.child_text("rootFolder"), Some("group-d1"));
        assert_eq!(
            rv.path(&["about", "apiVersion"]).map(Node::trimmed),
            Some("6.5")
        );
    }
}
