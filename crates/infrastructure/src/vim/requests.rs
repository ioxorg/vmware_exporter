//! Request bodies for the VIM calls the exporter makes (all present since vSphere 6.5).

use std::fmt::Write;

use super::soap::escape;

const NS: &str = r#"xmlns="urn:vim25""#;

/// Concatenates `render(item)` for every item.
fn join<T>(items: impl IntoIterator<Item = T>, render: impl Fn(T, &mut String)) -> String {
    let mut out = String::new();
    for item in items {
        render(item, &mut out);
    }
    out
}

fn this(kind: &str, id: &str) -> String {
    format!(r#"<_this type="{kind}">{}</_this>"#, escape(id))
}

pub fn retrieve_service_content() -> String {
    format!(
        r#"<RetrieveServiceContent {NS}><_this type="ServiceInstance">ServiceInstance</_this></RetrieveServiceContent>"#
    )
}

pub fn login(session_manager: &str, user: &str, password: &str) -> String {
    format!(
        "<Login {NS}>{}<userName>{}</userName><password>{}</password></Login>",
        this("SessionManager", session_manager),
        escape(user),
        escape(password)
    )
}

pub fn logout(session_manager: &str) -> String {
    format!(
        "<Logout {NS}>{}</Logout>",
        this("SessionManager", session_manager)
    )
}

pub fn create_container_view(view_manager: &str, root_folder: &str, types: &[&str]) -> String {
    let types = join(types.iter().copied(), |t, out| {
        let _ = write!(out, "<type>{}</type>", escape(t));
    });
    format!(
        r#"<CreateContainerView {NS}>{}<container type="Folder">{}</container>{types}<recursive>true</recursive></CreateContainerView>"#,
        this("ViewManager", view_manager),
        escape(root_folder)
    )
}

pub fn destroy_view(view: &str) -> String {
    format!(
        "<DestroyView {NS}>{}</DestroyView>",
        this("ContainerView", view)
    )
}

fn prop_set(kind: &str, paths: &[&str]) -> String {
    let paths = join(paths.iter().copied(), |p, out| {
        let _ = write!(out, "<pathSet>{}</pathSet>", escape(p));
    });
    format!(
        "<propSet><type>{}</type><all>false</all>{paths}</propSet>",
        escape(kind)
    )
}

/// Retrieves `specs` (`(type, property paths)`) for every object of a container view.
pub fn retrieve_view(
    collector: &str,
    view: &str,
    specs: &[(&str, &[&str])],
    max_objects: u32,
) -> String {
    let props: String = specs.iter().map(|(k, p)| prop_set(k, p)).collect();
    format!(
        concat!(
            "<RetrievePropertiesEx {ns}>{this}<specSet>{props}",
            r#"<objectSet><obj type="ContainerView">{view}</obj><skip>true</skip>"#,
            r#"<selectSet xsi:type="TraversalSpec"><name>view</name><type>ContainerView</type>"#,
            "<path>view</path><skip>false</skip></selectSet></objectSet></specSet>",
            "<options><maxObjects>{max}</maxObjects></options></RetrievePropertiesEx>"
        ),
        ns = NS,
        this = this("PropertyCollector", collector),
        props = props,
        view = escape(view),
        max = max_objects
    )
}

/// Retrieves properties of explicitly named objects of one type.
pub fn retrieve_objects(collector: &str, kind: &str, ids: &[&str], paths: &[&str]) -> String {
    let objects = join(ids.iter().copied(), |id, out| {
        let _ = write!(
            out,
            r#"<objectSet><obj type="{}">{}</obj></objectSet>"#,
            escape(kind),
            escape(id)
        );
    });
    format!(
        "<RetrievePropertiesEx {NS}>{}<specSet>{}{objects}</specSet><options/></RetrievePropertiesEx>",
        this("PropertyCollector", collector),
        prop_set(kind, paths)
    )
}

pub fn continue_retrieve(collector: &str, token: &str) -> String {
    format!(
        "<ContinueRetrievePropertiesEx {NS}>{}<token>{}</token></ContinueRetrievePropertiesEx>",
        this("PropertyCollector", collector),
        escape(token)
    )
}

/// One real-time sample (`intervalId=20`, `maxSample=1`) of the given counters for each entity.
pub fn query_perf(
    perf_manager: &str,
    entity_kind: &str,
    entities: &[&str],
    counter_ids: &[i32],
) -> String {
    let metrics = join(counter_ids.iter().copied(), |id, out| {
        let _ = write!(
            out,
            "<metricId><counterId>{id}</counterId><instance></instance></metricId>"
        );
    });
    let specs = join(entities.iter().copied(), |e, out| {
        let _ = write!(
            out,
            r#"<querySpec><entity type="{}">{}</entity><maxSample>1</maxSample>{metrics}<intervalId>20</intervalId></querySpec>"#,
            escape(entity_kind),
            escape(e)
        );
    });
    format!(
        "<QueryPerf {NS}>{}{specs}</QueryPerf>",
        this("PerformanceManager", perf_manager)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vim::xml::Node;

    fn parses(body: &str) -> Node {
        Node::parse(&crate::vim::soap::envelope(body)).unwrap()
    }

    #[test]
    fn login_escapes_credentials() {
        let n = parses(&login("SessionManager", "a&b", "p<w>\"'"));
        let login = n.path(&["Body", "Login"]).unwrap();
        assert_eq!(login.child_text("userName"), Some("a&b"));
        assert_eq!(login.child_text("password"), Some("p<w>\"'"));
    }

    #[test]
    fn simple_requests_are_well_formed() {
        for body in [
            retrieve_service_content(),
            logout("SessionManager"),
            destroy_view("view-1"),
            continue_retrieve("propertyCollector", "tok&en"),
        ] {
            parses(&body);
        }
        let n = parses(&continue_retrieve("pc", "tok&en"));
        assert_eq!(
            n.path(&["Body", "ContinueRetrievePropertiesEx"])
                .and_then(|c| c.child_text("token")),
            Some("tok&en")
        );
    }

    #[test]
    fn container_view_lists_all_types() {
        let n = parses(&create_container_view(
            "ViewManager",
            "group-d1",
            &["Folder", "Datacenter"],
        ));
        let c = n.path(&["Body", "CreateContainerView"]).unwrap();
        assert_eq!(c.children_named("type").count(), 2);
        assert_eq!(c.child_text("container"), Some("group-d1"));
    }

    #[test]
    fn retrieve_view_has_one_prop_set_per_type_and_traversal() {
        let body = retrieve_view(
            "propertyCollector",
            "view-1",
            &[
                ("VirtualMachine", &["name", "parent"]),
                ("Folder", &["name"]),
            ],
            100,
        );
        let n = parses(&body);
        let spec = n
            .path(&["Body", "RetrievePropertiesEx", "specSet"])
            .unwrap();
        assert_eq!(spec.children_named("propSet").count(), 2);
        let traversal = spec.path(&["objectSet", "selectSet"]).unwrap();
        assert_eq!(traversal.child_text("path"), Some("view"));
        assert_eq!(
            n.path(&["Body", "RetrievePropertiesEx", "options", "maxObjects"])
                .map(Node::trimmed),
            Some("100")
        );
    }

    #[test]
    fn retrieve_objects_names_each_object() {
        let n = parses(&retrieve_objects(
            "pc",
            "Alarm",
            &["alarm-1", "alarm-2"],
            &["info.name"],
        ));
        let spec = n
            .path(&["Body", "RetrievePropertiesEx", "specSet"])
            .unwrap();
        assert_eq!(spec.children_named("objectSet").count(), 2);
    }

    #[test]
    fn query_perf_has_spec_per_entity_with_all_counters() {
        let n = parses(&query_perf(
            "PerfMgr",
            "VirtualMachine",
            &["vm-1", "vm-2"],
            &[6, 1, 9],
        ));
        let q = n.path(&["Body", "QueryPerf"]).unwrap();
        let specs: Vec<_> = q.children_named("querySpec").collect();
        assert_eq!(specs.len(), 2);
        assert_eq!(specs[0].children_named("metricId").count(), 3);
        assert_eq!(specs[0].child_text("intervalId"), Some("20"));
        assert_eq!(specs[0].child_text("maxSample"), Some("1"));
    }
}
