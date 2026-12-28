use std::sync::Arc;

use prometheus_client::encoding::text::encode;
use prometheus_client::encoding::{EncodeLabelSet, EncodeLabelValue};
use prometheus_client::metrics::counter::Counter;
use prometheus_client::metrics::family::Family;
use prometheus_client::registry::Registry;

#[derive(Clone, Hash, PartialEq, Eq, EncodeLabelSet, Debug)]
struct Labels {
    method: Method,
    path: String,
}

#[derive(Clone, Hash, PartialEq, Eq, EncodeLabelValue, Debug)]
enum Method {
    Get,
    #[allow(dead_code)]
    Put,
}

#[test]
fn basic_flow() {
    let mut registry = Registry::default();

    let family = Family::<Labels, Counter>::default();
    registry.register("my_counter", "This is my counter", family.clone());

    // Record a single HTTP GET request.
    family
        .get_or_create(&Labels {
            method: Method::Get,
            path: "/metrics".to_string(),
        })
        .inc();

    // Encode all metrics in the registry in the text format.
    let mut buffer = String::new();
    encode(&mut buffer, &registry).unwrap();

    let expected = "# HELP my_counter This is my counter.\n".to_owned()
        + "# TYPE my_counter counter\n"
        + "my_counter_total{method=\"Get\",path=\"/metrics\"} 1\n"
        + "# EOF\n";
    assert_eq!(expected, buffer);
}

mod protobuf {
    use crate::{Labels, Method};
    use prometheus_client::encoding::prometheus_protobuf::encode;
    use prometheus_client::encoding::prometheus_protobuf::prometheus_data_model;
    use prometheus_client::metrics::counter::Counter;
    use prometheus_client::metrics::family::Family;
    use prometheus_client::registry::Registry;

    #[test]
    fn structs() {
        let mut registry = Registry::default();
        let family = Family::<Labels, Counter>::default();
        registry.register("my_counter", "This is my counter", family.clone());

        // Record a single HTTP GET request.
        family
            .get_or_create(&Labels {
                method: Method::Get,
                path: "/metrics".to_string(),
            })
            .inc();

        let mut metric_families = encode(&registry).unwrap();
        let mut family: prometheus_data_model::MetricFamily = metric_families.pop().unwrap();
        let metric: prometheus_data_model::Metric = family.metric.pop().unwrap();

        let method = &metric.label[0];
        assert_eq!("method", method.name);
        assert_eq!("Get", method.value);

        let path = &metric.label[1];
        assert_eq!("path", path.name);
        assert_eq!("/metrics", path.value);
    }

    #[test]
    fn enums() {
        let mut registry = Registry::default();
        let family = Family::<Labels, Counter>::default();
        registry.register("my_counter", "This is my counter", family.clone());

        // Record a single HTTP GET request.
        family
            .get_or_create(&Labels {
                method: Method::Get,
                path: "/metrics".to_string(),
            })
            .inc();

        let mut metric_families = encode(&registry).unwrap();
        let mut family: prometheus_data_model::MetricFamily = metric_families.pop().unwrap();
        let metric: prometheus_data_model::Metric = family.metric.pop().unwrap();

        let label = &metric.label[0];
        assert_eq!("method", label.name);
        assert_eq!("Get", label.value);
    }
}

#[test]
fn remap_keyword_identifiers() {
    #[derive(EncodeLabelSet, Hash, Clone, Eq, PartialEq, Debug)]
    struct Labels {
        // `r#type` is problematic as `r#` is not a valid OpenMetrics label name
        // but one needs to use keyword identifier syntax (aka. raw identifiers)
        // as `type` is a keyword.
        //
        // Test makes sure `r#type` is replaced by `type` in the OpenMetrics
        // output.
        r#type: u64,
    }

    let mut registry = Registry::default();
    let family = Family::<Labels, Counter>::default();
    registry.register("my_counter", "This is my counter", family.clone());

    // Record a single HTTP GET request.
    family.get_or_create(&Labels { r#type: 42 }).inc();

    // Encode all metrics in the registry in the text format.
    let mut buffer = String::new();
    encode(&mut buffer, &registry).unwrap();

    let expected = "# HELP my_counter This is my counter.\n".to_owned()
        + "# TYPE my_counter counter\n"
        + "my_counter_total{type=\"42\"} 1\n"
        + "# EOF\n";
    assert_eq!(expected, buffer);
}

#[test]
fn arc_string() {
    #[derive(EncodeLabelSet, Hash, Clone, Eq, PartialEq, Debug)]
    struct Labels {
        client_id: Arc<String>,
    }

    let mut registry = Registry::default();
    let family = Family::<Labels, Counter>::default();
    registry.register("my_counter", "This is my counter", family.clone());

    // Record a single HTTP GET request.
    let client_id = Arc::new("client_id".to_string());
    family
        .get_or_create(&Labels {
            client_id: client_id.clone(),
        })
        .inc();

    // Encode all metrics in the registry in the text format.
    let mut buffer = String::new();
    encode(&mut buffer, &registry).unwrap();

    let expected = "# HELP my_counter This is my counter.\n".to_owned()
        + "# TYPE my_counter counter\n"
        + "my_counter_total{client_id=\"client_id\"} 1\n"
        + "# EOF\n";
    assert_eq!(expected, buffer);
}

#[test]
fn flatten() {
    #[derive(EncodeLabelSet, Hash, Clone, Eq, PartialEq, Debug)]
    struct CommonLabels {
        a: u64,
        b: u64,
    }
    #[derive(EncodeLabelSet, Hash, Clone, Eq, PartialEq, Debug)]
    struct Labels {
        unique: u64,
        #[prometheus(flatten)]
        common: CommonLabels,
    }

    let mut registry = Registry::default();
    let family = Family::<Labels, Counter>::default();
    registry.register("my_counter", "This is my counter", family.clone());

    // Record a single HTTP GET request.
    family
        .get_or_create(&Labels {
            unique: 1,
            common: CommonLabels { a: 2, b: 3 },
        })
        .inc();

    // Encode all metrics in the registry in the text format.
    let mut buffer = String::new();
    encode(&mut buffer, &registry).unwrap();

    let expected = "# HELP my_counter This is my counter.\n".to_owned()
        + "# TYPE my_counter counter\n"
        + "my_counter_total{unique=\"1\",a=\"2\",b=\"3\"} 1\n"
        + "# EOF\n";
    assert_eq!(expected, buffer);
}

mod encode_with {
    use super::*;

    #[derive(Clone, Hash, PartialEq, Eq, Debug)]
    struct Verb(String);
    #[derive(Clone, Hash, PartialEq, Eq, Debug)]
    struct Code(u16);

    impl Verb {
        fn as_str(&self) -> &str {
            &self.0
        }
    }

    fn code_as_u16(code: &Code) -> u16 {
        code.0
    }

    fn is_error(code: &Code) -> bool {
        code.0 >= 500
    }

    trait Display {
        fn display(&self) -> &str;
    }

    impl Display for Verb {
        fn display(&self) -> &str {
            &self.0
        }
    }

    fn encode_labels<S>(labels: &S) -> String
    where
        S: EncodeLabelSet + std::hash::Hash + Clone + Eq + std::fmt::Debug + Send + Sync + 'static,
    {
        let mut registry = Registry::default();
        let family = Family::<S, Counter>::default();
        registry.register("c", "help", family.clone());
        family.get_or_create(labels).inc();
        let mut buffer = String::new();
        encode(&mut buffer, &registry).unwrap();
        let start = buffer.find('{').unwrap() + 1;
        buffer[start..buffer.find('}').unwrap()].to_string()
    }

    #[derive(EncodeLabelSet, Hash, Clone, Eq, PartialEq, Debug)]
    struct CommonLabels {
        a: u64,
    }

    #[derive(EncodeLabelSet, Hash, Clone, Eq, PartialEq, Debug)]
    struct Labels {
        #[prometheus(encode_with = Verb::as_str)]
        method: Verb,
        #[prometheus(encode_with = code_as_u16)]
        status: Code,
        #[prometheus(encode_with = self::is_error)]
        error: Code,
        #[prometheus(flatten)]
        common: CommonLabels,
        plain: u64,
    }

    fn labels() -> Labels {
        Labels {
            method: Verb("GET".to_string()),
            status: Code(503),
            error: Code(503),
            common: CommonLabels { a: 1 },
            plain: 2,
        }
    }

    #[test]
    fn text() {
        let mut registry = Registry::default();
        let family = Family::<Labels, Counter>::default();
        registry.register("my_counter", "This is my counter", family.clone());
        family.get_or_create(&labels()).inc();

        let mut buffer = String::new();
        encode(&mut buffer, &registry).unwrap();

        let expected = "# HELP my_counter This is my counter.\n".to_owned()
            + "# TYPE my_counter counter\n"
            + "my_counter_total{method=\"GET\",status=\"503\",error=\"true\",a=\"1\",plain=\"2\"} 1\n"
            + "# EOF\n";
        assert_eq!(expected, buffer);
    }

    #[test]
    fn qualified_path() {
        #[derive(EncodeLabelSet, Hash, Clone, Eq, PartialEq, Debug)]
        struct Labels {
            #[prometheus(encode_with = <Verb as Display>::display)]
            method: Verb,
        }

        let labels = Labels {
            method: Verb("GET".to_string()),
        };
        assert_eq!("method=\"GET\"", encode_labels(&labels));
    }

    #[test]
    fn path_from_macro() {
        macro_rules! labels {
            ($name:ident, $path:path) => {
                #[derive(EncodeLabelSet, Hash, Clone, Eq, PartialEq, Debug)]
                struct $name {
                    #[prometheus(encode_with = $path)]
                    status: Code,
                }
            };
        }
        labels!(Labels, code_as_u16);

        assert_eq!(
            "status=\"503\"",
            encode_labels(&Labels { status: Code(503) })
        );
    }

    #[test]
    fn protobuf() {
        use prometheus_client::encoding::prometheus_protobuf::encode;

        let mut registry = Registry::default();
        let family = Family::<Labels, Counter>::default();
        registry.register("my_counter", "This is my counter", family.clone());
        family.get_or_create(&labels()).inc();

        let mut metric_families = encode(&registry).unwrap();
        let metric = metric_families.pop().unwrap().metric.pop().unwrap();

        let pairs: Vec<(&str, &str)> = metric
            .label
            .iter()
            .map(|l| (l.name.as_str(), l.value.as_str()))
            .collect();
        assert_eq!(
            vec![
                ("method", "GET"),
                ("status", "503"),
                ("error", "true"),
                ("a", "1"),
                ("plain", "2"),
            ],
            pairs
        );
    }
}

#[test]
fn build() {
    let t = trybuild::TestCases::new();
    t.pass("tests/build/redefine-prelude-symbols.rs");
    t.compile_fail("tests/build/friendly-compilation-error-msg.rs");
    t.compile_fail("tests/build/encode-with-type-error.rs");
}
