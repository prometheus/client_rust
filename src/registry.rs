//! Metric registry implementation.
//!
//! See [`Registry`] for details.

use std::borrow::Cow;

use crate::collector::Collector;
use crate::encoding::{DescriptorEncoder, EncodeMetric};
use crate::metrics::MetricType;

/// A metric registry.
///
/// First off one registers metrics with the registry via
/// [`Registry::register`]. Later on the [`Registry`] is passed to an encoder
/// collecting samples of each metric by iterating all metrics in the
/// [`Registry`].
///
/// [`Registry`] is the core building block, generic over the metric type being
/// registered. Out of convenience, the generic type parameter is set to use
/// dynamic dispatching by default to be able to register different types of
/// metrics (e.g. [`Counter`](crate::metrics::counter::Counter) and
/// [`Gauge`](crate::metrics::gauge::Gauge)) with the same registry. Advanced
/// users might want to use their custom types.
///
/// ```
/// # use prometheus_client::encoding::text::encode;
/// # use prometheus_client::metrics::counter::{Atomic as _, Counter};
/// # use prometheus_client::metrics::gauge::{Atomic as _, Gauge};
/// # use prometheus_client::registry::Registry;
/// #
/// // Create a metric registry.
/// let mut registry = Registry::default();
///
/// let counter: Counter = Counter::default();
/// let gauge: Gauge = Gauge::default();
///
/// registry.register(
///   "my_counter",
///   "This is my counter",
///   counter.clone(),
/// );
/// registry.register(
///   "my_gauge",
///   "This is my gauge",
///   gauge.clone(),
/// );
///
/// # // Encode all metrics in the registry in the text format.
/// # let mut buffer = String::new();
/// # encode(&mut buffer, &registry).unwrap();
/// #
/// # let expected = "# HELP my_counter This is my counter.\n".to_owned() +
/// #                "# TYPE my_counter counter\n" +
/// #                "my_counter_total 0\n" +
/// #                "# HELP my_gauge This is my gauge.\n" +
/// #                "# TYPE my_gauge gauge\n" +
/// #                "my_gauge 0\n" +
/// #                "# EOF\n";
/// # assert_eq!(expected, buffer);
/// ```
#[derive(Debug, Default)]
pub struct Registry {
    prefix: Option<Prefix>,
    labels: Vec<(Cow<'static, str>, Cow<'static, str>)>,
    metrics: Vec<(Descriptor, Box<dyn Metric>)>,
    collectors: Vec<Box<dyn Collector>>,
    sub_registries: Vec<Registry>,
}

impl Registry {
    /// Creates a new default [`Registry`] with the given prefix.
    ///
    /// Note: The prefix must match `[a-zA-Z_:][a-zA-Z0-9_:]*`. Invalid prefixes
    /// panic when debug assertions are enabled.
    #[track_caller]
    pub fn with_prefix(prefix: impl Into<String>) -> Self {
        Self {
            prefix: Some(Prefix::new(prefix.into())),
            ..Default::default()
        }
    }

    /// Creates a new default [`Registry`] with the given labels.
    pub fn with_labels(
        labels: impl Iterator<Item = (Cow<'static, str>, Cow<'static, str>)>,
    ) -> Self {
        Self {
            labels: labels.into_iter().collect(),
            ..Default::default()
        }
    }

    /// Creates a new default [`Registry`] with the given prefix and labels.
    ///
    /// Note: The prefix must match `[a-zA-Z_:][a-zA-Z0-9_:]*`. Invalid prefixes
    /// panic when debug assertions are enabled.
    #[track_caller]
    pub fn with_prefix_and_labels(
        prefix: impl Into<String>,
        labels: impl Iterator<Item = (Cow<'static, str>, Cow<'static, str>)>,
    ) -> Self {
        Self {
            prefix: Some(Prefix::new(prefix.into())),
            labels: labels.into_iter().collect(),
            ..Default::default()
        }
    }

    /// Register a metric with the [`Registry`].
    ///
    /// Note: In the Open Metrics text exposition format some metric types have
    /// a special suffix, e.g. the
    /// [`Counter`](crate::metrics::counter::Counter`) metric with `_total`.
    /// These suffixes are inferred through the metric type and must not be
    /// appended to the metric name manually by the user.
    ///
    /// Note: A full stop punctuation mark (`.`) is automatically added to the
    /// passed help text unless it already ends with one.
    ///
    /// Note: Metric names (and units passed to [`Registry::register_with_unit`])
    /// must produce a valid Prometheus/OpenMetrics metric name matching
    /// `[a-zA-Z_:][a-zA-Z0-9_:]*`. Invalid names or units panic when debug
    /// assertions are enabled.
    ///
    /// Note: Registering a name that is already registered in this
    /// [`Registry`] is an error and panics when debug assertions are enabled.
    /// The check does not cover sub-registries. To expose a metric with
    /// varying label values use a [`Family`](crate::metrics::family::Family).
    ///
    /// Use [`Registry::register_with_unit`] whenever a unit for the given
    /// metric is known.
    ///
    /// ```
    /// # use prometheus_client::metrics::counter::{Atomic as _, Counter};
    /// # use prometheus_client::registry::{Registry, Unit};
    /// #
    /// let mut registry = Registry::default();
    /// let counter: Counter = Counter::default();
    ///
    /// registry.register("my_counter", "This is my counter", counter.clone());
    /// ```
    #[track_caller]
    pub fn register<N: Into<String>, H: Into<String>>(
        &mut self,
        name: N,
        help: H,
        metric: impl Metric,
    ) {
        self.priv_register(name, help, metric, None)
    }

    /// Register a metric with the [`Registry`] specifying the metric's unit.
    ///
    /// See [`Registry::register`] for additional documentation.
    ///
    /// Note: In the Open Metrics text exposition format units are appended to
    /// the metric name. This is done automatically. Users must not append the
    /// unit to the name manually.
    ///
    /// ```
    /// # use prometheus_client::metrics::counter::{Atomic as _, Counter};
    /// # use prometheus_client::registry::{Registry, Unit};
    /// #
    /// let mut registry = Registry::default();
    /// let counter: Counter = Counter::default();
    ///
    /// registry.register_with_unit(
    ///   "my_counter",
    ///   "This is my counter",
    ///   Unit::Seconds,
    ///   counter.clone(),
    /// );
    /// ```
    #[track_caller]
    pub fn register_with_unit<N: Into<String>, H: Into<String>>(
        &mut self,
        name: N,
        help: H,
        unit: Unit,
        metric: impl Metric,
    ) {
        self.priv_register(name, help, metric, Some(unit))
    }

    #[track_caller]
    fn priv_register<N: Into<String>, H: Into<String>>(
        &mut self,
        name: N,
        help: H,
        metric: impl Metric,
        unit: Option<Unit>,
    ) {
        let descriptor = Descriptor::new(name, help, unit);
        #[cfg(debug_assertions)]
        {
            if self.prefix.is_some() {
                assert!(
                    is_valid_metric_name_suffix(&descriptor.name),
                    "metric name {:?} must match [a-zA-Z0-9_:]+",
                    descriptor.name
                );
            } else {
                assert!(
                    is_valid_metric_name(&descriptor.name),
                    "metric name {:?} must match [a-zA-Z_:][a-zA-Z0-9_:]*",
                    descriptor.name
                );
            }
            if let Some(unit) = &descriptor.unit {
                assert!(
                    is_valid_metric_name_suffix(unit.as_str()),
                    "metric unit {:?} must match [a-zA-Z0-9_:]+",
                    unit.as_str()
                );
            }
        }
        debug_assert!(
            metric.metric_type() != MetricType::Counter || !descriptor.name.ends_with("_total"),
            "counter name {} must not end with _total, the suffix is added during encoding",
            descriptor.name
        );
        #[cfg(debug_assertions)]
        {
            let family_name: std::borrow::Cow<'_, str> = match &descriptor.unit {
                Some(unit) => format!("{}_{}", descriptor.name, unit.as_str()).into(),
                None => descriptor.name.as_str().into(),
            };
            assert!(
                !self
                    .metrics
                    .iter()
                    .any(|(d, _)| d.exposed_name_eq(&family_name)),
                "metric name {} is already registered in this registry",
                family_name
            );
        }
        self.metrics.push((descriptor, Box::new(metric)));
    }

    /// Register a [`Collector`].
    ///
    /// ```
    /// # use prometheus_client::metrics::counter::ConstCounter;
    /// # use prometheus_client::registry::Registry;
    /// # use prometheus_client::collector::Collector;
    /// # use prometheus_client::encoding::{DescriptorEncoder, EncodeMetric};
    /// #
    /// #[derive(Debug)]
    /// struct MyCollector {}
    ///
    /// impl Collector for MyCollector {
    ///     fn encode(&self, mut encoder: DescriptorEncoder) -> Result<(), std::fmt::Error> {
    ///         let counter = ConstCounter::new(42u64);
    ///         let metric_encoder = encoder.encode_descriptor(
    ///             "my_counter",
    ///             "some help",
    ///             None,
    ///             counter.metric_type(),
    ///         )?;
    ///         counter.encode(metric_encoder)?;
    ///         Ok(())
    ///     }
    /// }
    ///
    /// let my_collector = Box::new(MyCollector{});
    ///
    /// let mut registry = Registry::default();
    ///
    /// registry.register_collector(my_collector);
    /// ```
    pub fn register_collector(&mut self, collector: Box<dyn Collector>) {
        self.collectors.push(collector);
    }

    /// Create a sub-registry to register metrics with a common prefix.
    ///
    /// Say you would like to prefix one set of metrics with `subsystem_a` and
    /// one set of metrics with `subsystem_b`. Instead of prefixing each metric
    /// with the corresponding subsystem string individually, you can create two
    /// sub-registries like demonstrated below.
    ///
    /// This can be used to pass a prefixed sub-registry down to a subsystem of
    /// your architecture automatically adding a prefix to each metric the
    /// subsystem registers.
    ///
    /// ```
    /// # use prometheus_client::metrics::counter::{Atomic as _, Counter};
    /// # use prometheus_client::registry::{Registry, Unit};
    /// #
    /// let mut registry = Registry::default();
    ///
    /// let subsystem_a_counter_1: Counter = Counter::default();
    /// let subsystem_a_counter_2: Counter = Counter::default();
    ///
    /// let subsystem_a_registry = registry.sub_registry_with_prefix("subsystem_a");
    /// subsystem_a_registry.register("counter_1", "", subsystem_a_counter_1.clone());
    /// subsystem_a_registry.register("counter_2", "", subsystem_a_counter_2.clone());
    ///
    /// let subsystem_b_counter_1: Counter = Counter::default();
    /// let subsystem_b_counter_2: Counter = Counter::default();
    ///
    /// let subsystem_b_registry = registry.sub_registry_with_prefix("subsystem_b");
    /// subsystem_b_registry.register("counter_1", "", subsystem_b_counter_1.clone());
    /// subsystem_b_registry.register("counter_2", "", subsystem_b_counter_2.clone());
    /// ```
    ///
    /// Note: The prefix must produce a valid Prometheus/OpenMetrics metric name
    /// prefix matching `[a-zA-Z_:][a-zA-Z0-9_:]*`. Invalid prefixes panic when
    /// debug assertions are enabled.
    ///
    /// See [`Registry::sub_registry_with_label`] for the same functionality,
    /// but namespacing with a label instead of a metric name prefix.
    #[track_caller]
    pub fn sub_registry_with_prefix<P: AsRef<str>>(&mut self, prefix: P) -> &mut Self {
        let prefix = prefix.as_ref();
        let combined = match &self.prefix {
            Some(existing) => {
                #[cfg(debug_assertions)]
                assert!(
                    is_valid_metric_name_suffix(prefix),
                    "metric prefix {:?} must match [a-zA-Z0-9_:]+",
                    prefix
                );
                Prefix(format!("{}_{}", existing.0, prefix))
            }
            None => Prefix::new(prefix.to_owned()),
        };
        let sub_registry = Registry {
            prefix: Some(combined),
            labels: self.labels.clone(),
            ..Default::default()
        };

        self.priv_sub_registry(sub_registry)
    }

    /// Like [`Registry::sub_registry_with_prefix`] but with a label instead.
    pub fn sub_registry_with_label(
        &mut self,
        label: (Cow<'static, str>, Cow<'static, str>),
    ) -> &mut Self {
        self.sub_registry_with_labels(std::iter::once(label))
    }

    /// Like [`Registry::sub_registry_with_prefix`] but with multiple labels instead.
    pub fn sub_registry_with_labels(
        &mut self,
        labels: impl Iterator<Item = (Cow<'static, str>, Cow<'static, str>)>,
    ) -> &mut Self {
        let mut new_labels = self.labels.clone();
        new_labels.extend(labels);

        let sub_registry = Registry {
            prefix: self.prefix.clone(),
            labels: new_labels,
            ..Default::default()
        };

        self.priv_sub_registry(sub_registry)
    }

    fn priv_sub_registry(&mut self, sub_registry: Self) -> &mut Self {
        self.sub_registries.push(sub_registry);

        self.sub_registries
            .last_mut()
            .expect("sub_registries not to be empty.")
    }

    pub(crate) fn encode(&self, encoder: &mut DescriptorEncoder) -> Result<(), std::fmt::Error> {
        for (descriptor, metric) in self.metrics.iter().filter(|(_, m)| !m.is_empty()) {
            let mut descriptor_encoder =
                encoder.with_prefix_and_labels(self.prefix.as_ref(), &self.labels);
            let metric_encoder = descriptor_encoder.encode_descriptor(
                &descriptor.name,
                &descriptor.help,
                descriptor.unit.as_ref(),
                EncodeMetric::metric_type(metric.as_ref()),
            )?;
            metric.encode(metric_encoder)?;
        }

        for collector in self.collectors.iter() {
            let descriptor_encoder =
                encoder.with_prefix_and_labels(self.prefix.as_ref(), &self.labels);
            collector.encode(descriptor_encoder)?;
        }

        for registry in self.sub_registries.iter() {
            registry.encode(encoder)?;
        }

        Ok(())
    }
}

/// Metric prefix
#[derive(Clone, Debug)]
pub(crate) struct Prefix(String);

impl Prefix {
    #[track_caller]
    fn new(prefix: String) -> Self {
        #[cfg(debug_assertions)]
        assert!(
            is_valid_metric_name(&prefix),
            "metric prefix {:?} must match [a-zA-Z_:][a-zA-Z0-9_:]*",
            prefix
        );
        Self(prefix)
    }

    pub(crate) fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

impl From<String> for Prefix {
    #[track_caller]
    fn from(s: String) -> Self {
        Prefix::new(s)
    }
}

#[cfg(debug_assertions)]
fn is_valid_metric_name_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b':'
}

#[cfg(debug_assertions)]
fn is_valid_metric_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    matches!(bytes.next(), Some(b) if b.is_ascii_alphabetic() || b == b'_' || b == b':')
        && bytes.all(is_valid_metric_name_char)
}

#[cfg(debug_assertions)]
fn is_valid_metric_name_suffix(suffix: &str) -> bool {
    !suffix.is_empty() && suffix.bytes().all(is_valid_metric_name_char)
}

/// OpenMetrics metric descriptor.
#[derive(Debug, Clone)]
struct Descriptor {
    name: String,
    help: String,
    unit: Option<Unit>,
}

impl Descriptor {
    /// Create new [`Descriptor`].
    fn new<N: Into<String>, H: Into<String>>(name: N, help: H, unit: Option<Unit>) -> Self {
        let mut help = help.into();
        help = help.trim_end().to_owned();
        if !help.ends_with('.') {
            help.push('.');
        }
        Self {
            name: name.into(),
            help,
            unit,
        }
    }

    #[cfg(debug_assertions)]
    fn exposed_name_eq(&self, family_name: &str) -> bool {
        match &self.unit {
            None => self.name == family_name,
            Some(unit) => {
                family_name
                    .strip_prefix(self.name.as_str())
                    .and_then(|rest| rest.strip_prefix('_'))
                    == Some(unit.as_str())
            }
        }
    }
}

/// Metric units recommended by Open Metrics.
///
/// See [`Unit::Other`] to specify alternative units.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[allow(missing_docs)]
pub enum Unit {
    Amperes,
    Bytes,
    Celsius,
    Grams,
    Joules,
    Meters,
    Ratios,
    Seconds,
    Volts,
    Other(String),
}

impl Unit {
    /// Returns the given Unit's str representation.
    pub fn as_str(&self) -> &str {
        match self {
            Unit::Amperes => "amperes",
            Unit::Bytes => "bytes",
            Unit::Celsius => "celsius",
            Unit::Grams => "grams",
            Unit::Joules => "joules",
            Unit::Meters => "meters",
            Unit::Ratios => "ratios",
            Unit::Seconds => "seconds",
            Unit::Volts => "volts",
            Unit::Other(other) => other.as_str(),
        }
    }
}

/// Super trait representing an abstract Prometheus metric.
pub trait Metric: crate::encoding::EncodeMetric + Send + Sync + std::fmt::Debug + 'static {}

impl<T> Metric for T where T: crate::encoding::EncodeMetric + Send + Sync + std::fmt::Debug + 'static
{}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metrics::{counter::Counter, gauge::Gauge};

    #[test]
    #[cfg_attr(debug_assertions, should_panic(expected = "must not end with _total"))]
    fn register_counter_with_total_suffix() {
        let counter: Counter = Counter::default();
        Registry::default().register("my_counter_total", "", counter);
    }

    #[test]
    fn register_gauge_with_total_suffix() {
        let gauge: Gauge = Gauge::default();
        Registry::default().register("my_gauge_total", "", gauge);
    }

    #[test]
    fn help_text_already_ending_with_period_is_not_duplicated() {
        let mut registry = Registry::default();
        registry.register(
            "with_period",
            "This is my counter.",
            Counter::<u64>::default(),
        );
        registry.register(
            "without_period",
            "This is my counter",
            Counter::<u64>::default(),
        );
        registry.register(
            "with_period_and_trailing_space",
            "This is my counter. ",
            Counter::<u64>::default(),
        );

        let mut encoded = String::new();
        crate::encoding::text::encode(&mut encoded, &registry).unwrap();

        assert!(encoded.contains("# HELP with_period This is my counter.\n"));
        assert!(encoded.contains("# HELP without_period This is my counter.\n"));
        assert!(encoded.contains("# HELP with_period_and_trailing_space This is my counter.\n"));
        assert!(!encoded.contains(".."));
    }

    #[test]
    #[cfg_attr(
        debug_assertions,
        should_panic(expected = "metric name my_counter is already registered")
    )]
    fn register_same_name_twice() {
        let mut registry = Registry::default();
        registry.register("my_counter", "help", Counter::<u64>::default());
        registry.register("my_counter", "help", Counter::<u64>::default());
    }

    #[test]
    #[cfg_attr(
        debug_assertions,
        should_panic(expected = "metric name size_bytes is already registered")
    )]
    fn register_same_exposed_name_with_and_without_unit() {
        let mut registry = Registry::default();
        registry.register_with_unit("size", "help", Unit::Bytes, Counter::<u64>::default());
        registry.register("size_bytes", "help", Counter::<u64>::default());
    }

    #[test]
    fn register_same_name_with_different_unit() {
        let mut registry = Registry::default();
        registry.register("size", "help", Counter::<u64>::default());
        registry.register_with_unit("size", "help", Unit::Bytes, Counter::<u64>::default());

        let mut encoded = String::new();
        crate::encoding::text::encode(&mut encoded, &registry).unwrap();
        assert!(encoded.contains("# TYPE size counter\n"));
        assert!(encoded.contains("# TYPE size_bytes counter\n"));
    }

    #[test]
    fn register_same_name_in_sub_registry() {
        let mut registry = Registry::default();
        registry.register("size", "help", Counter::<u64>::default());
        registry.sub_registry_with_prefix("sub").register(
            "size",
            "help",
            Counter::<u64>::default(),
        );

        let mut encoded = String::new();
        crate::encoding::text::encode(&mut encoded, &registry).unwrap();
        assert!(encoded.contains("# TYPE size counter\n"));
        assert!(encoded.contains("# TYPE sub_size counter\n"));
    }

    #[test]
    #[cfg_attr(
        debug_assertions,
        should_panic(expected = "metric name \"my counter\" must match")
    )]
    fn register_metric_name_with_space() {
        Registry::default().register("my counter", "help", Counter::<u64>::default());
    }

    #[test]
    #[cfg_attr(
        debug_assertions,
        should_panic(expected = "metric name \"my-counter\" must match")
    )]
    fn register_metric_name_with_invalid_char() {
        Registry::default().register("my-counter", "help", Counter::<u64>::default());
    }

    #[test]
    #[cfg_attr(
        debug_assertions,
        should_panic(expected = "metric name \"1_counter\" must match")
    )]
    fn register_metric_name_starting_with_digit() {
        Registry::default().register("1_counter", "help", Counter::<u64>::default());
    }

    #[test]
    #[cfg_attr(
        debug_assertions,
        should_panic(expected = "metric name \"\" must match")
    )]
    fn register_empty_metric_name() {
        Registry::default().register("", "help", Counter::<u64>::default());
    }

    #[test]
    #[cfg_attr(
        debug_assertions,
        should_panic(expected = "metric name \"\" must match")
    )]
    fn register_empty_metric_name_in_prefixed_registry() {
        Registry::with_prefix("http").register("", "help", Counter::<u64>::default());
    }

    #[test]
    #[cfg_attr(
        debug_assertions,
        should_panic(expected = "metric unit \"per second\" must match")
    )]
    fn register_invalid_unit() {
        Registry::default().register_with_unit(
            "rate",
            "help",
            Unit::Other("per second".to_owned()),
            Counter::<u64>::default(),
        );
    }

    #[test]
    #[cfg_attr(
        debug_assertions,
        should_panic(expected = "metric prefix \"my prefix\" must match")
    )]
    fn with_prefix_invalid() {
        let _ = Registry::with_prefix("my prefix");
    }

    #[test]
    #[cfg_attr(
        debug_assertions,
        should_panic(expected = "metric prefix \"1_sub\" must match")
    )]
    fn sub_registry_with_prefix_invalid() {
        let mut registry = Registry::default();
        let _ = registry.sub_registry_with_prefix("1_sub");
    }

    #[test]
    #[cfg_attr(
        debug_assertions,
        should_panic(expected = "metric prefix \"my sub\" must match")
    )]
    fn sub_registry_nested_prefix_invalid() {
        let mut registry = Registry::with_prefix("http");
        let _ = registry.sub_registry_with_prefix("my sub");
    }

    #[test]
    fn register_valid_metric_names() {
        let mut registry = Registry::default();
        registry.register("_internal", "help", Counter::<u64>::default());
        registry.register(":recording:rule_1", "help", Counter::<u64>::default());
        registry.register_with_unit(
            "latency",
            "help",
            Unit::Other("100ms".to_owned()),
            Counter::<u64>::default(),
        );
        let http = registry.sub_registry_with_prefix("http");
        http.register("2xx_requests", "help", Counter::<u64>::default());
        http.sub_registry_with_prefix("2xx")
            .register("count", "help", Counter::<u64>::default());

        let mut encoded = String::new();
        crate::encoding::text::encode(&mut encoded, &registry).unwrap();
        assert!(encoded.contains("# TYPE _internal counter\n"));
        assert!(encoded.contains("# TYPE :recording:rule_1 counter\n"));
        assert!(encoded.contains("# TYPE latency_100ms counter\n"));
        assert!(encoded.contains("# TYPE http_2xx_requests counter\n"));
        assert!(encoded.contains("# TYPE http_2xx_count counter\n"));
    }
}
