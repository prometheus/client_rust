//! Prometheus text format (version 0.0.4) implementation.
//!
//! ```
//! # use prometheus_client::encoding::prometheus_text::encode;
//! # use prometheus_client::metrics::counter::Counter;
//! # use prometheus_client::registry::Registry;
//! #
//! # let mut registry = Registry::default();
//! # let counter: Counter = Counter::default();
//! # registry.register(
//! #   "my_counter",
//! #   "This is my counter",
//! #   counter.clone(),
//! # );
//! # counter.inc();
//! let mut buffer = String::new();
//! encode(&mut buffer, &registry).unwrap();
//!
//! let expected = "# HELP my_counter_total This is my counter.\n".to_owned() +
//!                "# TYPE my_counter_total counter\n" +
//!                "my_counter_total 1\n";
//! assert_eq!(expected, buffer);
//! ```

use crate::encoding::text::{EncodedLabels, LabelList, TextBuf};
use crate::encoding::{
    EncodeExemplarValue, EncodeLabelSet, EncodeLabelValue, LabelValueEncoder, NativeHistogram,
    NoLabelSet,
};
use crate::metrics::exemplar::Exemplar;
use crate::metrics::MetricType;
use crate::registry::{Prefix, Registry, Unit};

use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt::Write;
use std::time::SystemTime;

/// The `Content-Type` of the Prometheus text format (version 0.0.4).
///
/// Equivalent to `expfmt.FmtText` in Go's
/// [`prometheus/common`](https://github.com/prometheus/common/blob/main/expfmt/expfmt.go).
pub const CONTENT_TYPE: &str = "text/plain; version=0.0.4; charset=utf-8";

/// Encode the metrics registered with the provided [`Registry`] into the
/// provided [`Write`]r using the Prometheus text format (version 0.0.4).
///
/// # Examples
///
/// ```no_run
/// # use prometheus_client::encoding::prometheus_text::encode;
/// # use prometheus_client::metrics::counter::Counter;
/// # use prometheus_client::registry::Registry;
/// #
/// let mut registry = Registry::default();
/// let counter: Counter = Counter::default();
/// registry.register("my_counter", "This is my counter", counter.clone());
///
/// let mut buffer = String::new();
/// encode(&mut buffer, &registry)?;
/// # Ok::<(), std::fmt::Error>(())
/// ```
pub fn encode<W>(writer: &mut W, registry: &Registry) -> Result<(), std::fmt::Error>
where
    W: Write,
{
    let mut buffer = TextBuf::new_buffer();
    let mut encoded_labels = EncodedLabels::default();
    registry.encode(
        &mut DescriptorEncoder::new(TextBuf::new(&mut buffer, writer), &mut encoded_labels).into(),
    )?;
    writer.write_str(&buffer)
}

pub(crate) struct DescriptorEncoder<'a> {
    writer: TextBuf<'a>,
    encoded_labels: &'a mut EncodedLabels,
    prefix: Option<&'a Prefix>,
    labels: &'a [(Cow<'static, str>, Cow<'static, str>)],
}

impl std::fmt::Debug for DescriptorEncoder<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DescriptorEncoder").finish()
    }
}

impl<'a> DescriptorEncoder<'a> {
    pub(crate) fn new(
        writer: TextBuf<'a>,
        encoded_labels: &'a mut EncodedLabels,
    ) -> DescriptorEncoder<'a> {
        DescriptorEncoder {
            writer,
            encoded_labels,
            prefix: Default::default(),
            labels: Default::default(),
        }
    }

    pub(crate) fn with_prefix_and_labels<'s>(
        &'s mut self,
        prefix: Option<&'s Prefix>,
        labels: &'s [(Cow<'static, str>, Cow<'static, str>)],
    ) -> DescriptorEncoder<'s> {
        DescriptorEncoder {
            prefix,
            labels,
            writer: self.writer.reborrow(),
            encoded_labels: &mut *self.encoded_labels,
        }
    }

    pub fn encode_descriptor<'s>(
        &'s mut self,
        name: &'s str,
        help: &str,
        unit: Option<&'s Unit>,
        metric_type: MetricType,
    ) -> Result<MetricEncoder<'s>, std::fmt::Error> {
        self.writer.write_str("# HELP ")?;
        self.metric_encoder(name, unit, metric_type)
            .write_name("")?;
        self.writer.write_str(" ")?;
        let needs_escaping = help
            .bytes()
            .fold(false, |found, byte| found | matches!(byte, b'\\' | b'\n'));
        if needs_escaping {
            self.write_escaped(help)?;
        } else {
            self.writer.write_str(help)?;
        }
        self.writer.write_str("\n")?;

        let mut encoder = self.metric_encoder(name, unit, metric_type);
        encoder.writer.write_str("# TYPE ")?;
        encoder.write_name("")?;
        encoder.writer.write_str(match metric_type {
            MetricType::Counter => " counter\n",
            MetricType::Gauge | MetricType::Info => " gauge\n",
            MetricType::Histogram => " histogram\n",
            MetricType::Unknown => " untyped\n",
        })?;

        Ok(encoder)
    }

    fn metric_encoder<'s>(
        &'s mut self,
        name: &'s str,
        unit: Option<&'s Unit>,
        metric_type: MetricType,
    ) -> MetricEncoder<'s> {
        MetricEncoder {
            writer: self.writer.reborrow(),
            encoded_labels: &mut *self.encoded_labels,
            name: MetricName {
                prefix: self.prefix,
                name,
                unit,
                metric_type,
            },
            const_labels: self.labels,
            family_labels: None,
        }
    }

    #[cold]
    fn write_escaped(&mut self, help: &str) -> Result<(), std::fmt::Error> {
        let mut last = 0;
        for (index, byte) in help.bytes().enumerate() {
            let escaped = match byte {
                b'\\' => "\\\\",
                b'\n' => "\\n",
                _ => continue,
            };
            self.writer.write_str(&help[last..index])?;
            self.writer.write_str(escaped)?;
            last = index + 1;
        }
        self.writer.write_str(&help[last..])
    }
}

pub(crate) struct MetricEncoder<'a> {
    writer: TextBuf<'a>,
    /// Reused across histograms to cache their const and family labels.
    encoded_labels: &'a mut EncodedLabels,
    name: MetricName<'a>,
    const_labels: &'a [(Cow<'static, str>, Cow<'static, str>)],
    family_labels: Option<&'a dyn EncodeLabelSet>,
}

impl std::fmt::Debug for MetricEncoder<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let labels = TextBuf::encode_to_string(|buf| match self.family_labels {
            Some(l) => LabelList::new("").encode(buf, l),
            None => Ok(()),
        })?;

        f.debug_struct("Encoder")
            .field("name", &self.name.name)
            .field("prefix", &self.name.prefix)
            .field("unit", &self.name.unit)
            .field("metric_type", &self.name.metric_type.as_str())
            .field("const_labels", &self.const_labels)
            .field("labels", &labels.as_str())
            .finish()
    }
}

impl MetricEncoder<'_> {
    pub fn encode_counter<
        S: EncodeLabelSet,
        CounterValue: super::EncodeCounterValue,
        ExemplarValue: EncodeExemplarValue,
    >(
        &mut self,
        v: &CounterValue,
        _exemplar: Option<&Exemplar<S, ExemplarValue>>,
        // The Prometheus text format has no created sample.
        _created: Option<SystemTime>,
    ) -> Result<(), std::fmt::Error> {
        self.write_name("")?;
        self.write_labels::<NoLabelSet>(None)?;
        v.encode(
            &mut CounterValueEncoder {
                writer: self.writer.reborrow(),
            }
            .into(),
        )?;
        self.writer.write_str("\n")
    }

    pub fn encode_gauge<GaugeValue: super::EncodeGaugeValue>(
        &mut self,
        v: &GaugeValue,
    ) -> Result<(), std::fmt::Error> {
        self.write_name("")?;
        self.write_labels::<NoLabelSet>(None)?;
        v.encode(
            &mut GaugeValueEncoder {
                writer: self.writer.reborrow(),
            }
            .into(),
        )?;
        self.writer.write_str("\n")
    }

    pub fn encode_info<S: EncodeLabelSet>(&mut self, label_set: &S) -> Result<(), std::fmt::Error> {
        self.write_name("")?;
        self.write_labels(Some(label_set))?;
        self.writer.write_str(" 1\n")
    }

    pub fn encode_family<'s, S: EncodeLabelSet>(
        &'s mut self,
        label_set: &'s S,
    ) -> Result<MetricEncoder<'s>, std::fmt::Error> {
        debug_assert!(self.family_labels.is_none());

        Ok(MetricEncoder {
            writer: self.writer.reborrow(),
            encoded_labels: &mut *self.encoded_labels,
            name: self.name,
            const_labels: self.const_labels,
            family_labels: Some(label_set),
        })
    }

    pub fn encode_histogram<S: EncodeLabelSet>(
        &mut self,
        sum: f64,
        count: u64,
        buckets: &[(f64, u64)],
        _exemplars: Option<&HashMap<usize, Exemplar<S, f64>>>,
        _created: Option<SystemTime>,
    ) -> Result<(), std::fmt::Error> {
        // Encode the const and family labels once and reuse them for every
        // line. Borrow the fields separately, so the cached labels can be read
        // while writing.
        let Self {
            writer,
            encoded_labels,
            name,
            const_labels,
            family_labels,
        } = self;
        encoded_labels.fill(const_labels, *family_labels)?;
        Self::write_histogram_lines(
            writer.reborrow(),
            *name,
            encoded_labels,
            sum,
            count,
            buckets,
        )
    }

    /// Writes the bucket, `_sum` and `_count` lines of a histogram whose
    /// const and family labels are encoded in `labels`.
    fn write_histogram_lines(
        mut writer: TextBuf<'_>,
        name: MetricName<'_>,
        labels: &EncodedLabels,
        sum: f64,
        count: u64,
        buckets: &[(f64, u64)],
    ) -> Result<(), std::fmt::Error> {
        let mut cumulative = 0;
        let mut inf_seen = false;
        for (upper_bound, count) in buckets {
            cumulative += count;
            name.write(&mut writer, "_bucket")?;
            inf_seen |= *upper_bound == f64::INFINITY;
            Self::write_labels_raw(
                writer.reborrow(),
                labels,
                Some(&[("le", GoFloat(*upper_bound))]),
            )?;
            write_u64(&mut writer, cumulative)?;
        }

        if !inf_seen {
            name.write(&mut writer, "_bucket")?;
            Self::write_labels_raw(writer.reborrow(), labels, Some(&[("le", "+Inf")]))?;
            write_u64(&mut writer, count)?;
        }

        name.write(&mut writer, "_sum")?;
        Self::write_labels_raw::<NoLabelSet>(writer.reborrow(), labels, None)?;
        writer.write_str(" ")?;
        writer.write_str(format_float(&mut zmij::Buffer::new(), sum))?;
        writer.write_str("\n")?;

        name.write(&mut writer, "_count")?;
        Self::write_labels_raw::<NoLabelSet>(writer.reborrow(), labels, None)?;
        write_u64(&mut writer, count)
    }

    pub fn encode_histogram_with_native<S: EncodeLabelSet>(
        &mut self,
        sum: f64,
        count: u64,
        buckets: &[(f64, u64)],
        exemplars: Option<&HashMap<usize, Exemplar<S, f64>>>,
        _native: NativeHistogram<'_>,
    ) -> Result<(), std::fmt::Error> {
        self.encode_histogram(sum, count, buckets, exemplars, None)
    }

    fn write_name(&mut self, suffix: &str) -> Result<(), std::fmt::Error> {
        self.name.write(&mut self.writer, suffix)
    }

    fn write_labels<S: EncodeLabelSet>(
        &mut self,
        additional_labels: Option<&S>,
    ) -> Result<(), std::fmt::Error> {
        let mut list = LabelList::new("{");
        list.encode(self.writer.reborrow(), &self.const_labels)?;
        if let Some(labels) = self.family_labels {
            list.encode(self.writer.reborrow(), labels)?;
        }
        if let Some(labels) = additional_labels {
            list.encode(self.writer.reborrow(), labels)?;
        }
        list.finish(self.writer.reborrow(), "}")
    }

    /// Like [`Self::write_labels`], but with the const and family labels
    /// replaced by `cached`, which encodes them once for many lines.
    fn write_labels_raw<S: EncodeLabelSet>(
        mut writer: TextBuf<'_>,
        cached: &EncodedLabels,
        additional_labels: Option<&S>,
    ) -> Result<(), std::fmt::Error> {
        let mut list = LabelList::new("{");
        list.encode_raw(writer.reborrow(), cached)?;
        if let Some(labels) = additional_labels {
            list.encode(writer.reborrow(), labels)?;
        }
        list.finish(writer, "}")
    }
}

/// Writes ` v` and ends the line.
fn write_u64(writer: &mut TextBuf<'_>, v: u64) -> Result<(), std::fmt::Error> {
    writer.write_str(" ")?;
    writer.write_str(itoa::Buffer::new().format(v))?;
    writer.write_str("\n")
}

/// The parts of a metric's name: `[prefix_]name[_unit]`, plus the suffix the
/// Prometheus text format adds for counters and infos.
#[derive(Debug, Clone, Copy)]
struct MetricName<'a> {
    prefix: Option<&'a Prefix>,
    name: &'a str,
    unit: Option<&'a Unit>,
    metric_type: MetricType,
}

impl MetricName<'_> {
    /// Writes the name followed by `suffix`, e.g. `"_bucket"` (or `""`).
    fn write(self, writer: &mut TextBuf<'_>, suffix: &str) -> Result<(), std::fmt::Error> {
        if let Some(prefix) = self.prefix {
            writer.write_str(prefix.as_str())?;
            writer.write_str("_")?;
        }
        writer.write_str(self.name)?;
        if let Some(unit) = self.unit {
            writer.write_str("_")?;
            writer.write_str(unit.as_str())?;
        }
        match self.metric_type {
            MetricType::Counter => writer.write_str("_total")?,
            MetricType::Info => writer.write_str("_info")?,
            MetricType::Gauge | MetricType::Histogram | MetricType::Unknown => {}
        }
        writer.write_str(suffix)
    }
}

pub(crate) struct CounterValueEncoder<'a> {
    writer: TextBuf<'a>,
}

impl std::fmt::Debug for CounterValueEncoder<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CounterValueEncoder").finish()
    }
}

impl CounterValueEncoder<'_> {
    pub fn encode_f64(&mut self, v: f64) -> Result<(), std::fmt::Error> {
        self.writer.write_str(" ")?;
        self.writer
            .write_str(format_float(&mut zmij::Buffer::new(), v))
    }

    pub fn encode_u64(&mut self, v: u64) -> Result<(), std::fmt::Error> {
        self.writer.write_str(" ")?;
        self.writer.write_str(itoa::Buffer::new().format(v))
    }
}

pub(crate) struct GaugeValueEncoder<'a> {
    writer: TextBuf<'a>,
}

impl std::fmt::Debug for GaugeValueEncoder<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GaugeValueEncoder").finish()
    }
}

impl GaugeValueEncoder<'_> {
    pub fn encode_u32(&mut self, v: u32) -> Result<(), std::fmt::Error> {
        self.writer.write_str(" ")?;
        self.writer.write_str(itoa::Buffer::new().format(v))
    }

    pub fn encode_u64(&mut self, v: u64) -> Result<(), std::fmt::Error> {
        self.writer.write_str(" ")?;
        self.writer.write_str(itoa::Buffer::new().format(v))
    }

    pub fn encode_i64(&mut self, v: i64) -> Result<(), std::fmt::Error> {
        self.writer.write_str(" ")?;
        self.writer.write_str(itoa::Buffer::new().format(v))
    }

    pub fn encode_f64(&mut self, v: f64) -> Result<(), std::fmt::Error> {
        self.writer.write_str(" ")?;
        self.writer
            .write_str(format_float(&mut zmij::Buffer::new(), v))
    }
}

fn format_float(buf: &mut zmij::Buffer, value: f64) -> &str {
    if value.is_finite() {
        buf.format_finite(value)
    } else {
        format_nonfinite(value)
    }
}

/// Formats an `f64` the way client_golang's `expfmt` writes histogram `le`
/// labels, i.e. Go's `strconv.FormatFloat(v, 'g', -1, 64)` with `0`, `+Inf`,
/// `-Inf` and `NaN` special cased. This keeps series identical to those
/// exposed by Go clients.
///
/// Note: Rust and Go break ties between equally short digit strings
/// differently, so in rare cases the last digit can differ from Go
/// (e.g. `562949953421312.25`). Typical bucket bounds are unaffected.
///
/// Formatting happens entirely on the stack.
#[repr(transparent)]
struct GoFloat(f64);

impl std::fmt::Display for GoFloat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let v = self.0;
        // Fast path: Go prints whole numbers below 1e6 as plain integers.
        if v.fract() == 0.0 && v.abs() < 1e6 {
            return f.write_str(itoa::Buffer::new().format(v as i64));
        }
        // Go's shortest `%g` uses exponent notation iff the decimal exponent is
        // `< -4` or `>= 6`, i.e. iff `|v|` is outside `[1e-4, 1e6)`. Inside that
        // range Rust's `Display` prints the same digits. Outside of it, Rust's
        // `{:e}` only differs in the exponent (`1e6` vs. `1e+06`).
        if (1e-4..1e6).contains(&v.abs()) {
            return write!(f, "{v}");
        }
        if !v.is_finite() {
            return f.write_str(format_nonfinite(v));
        }

        let mut sci = SciBuffer::default();
        write!(sci, "{v:e}")?;
        let s = sci.as_str()?;
        let e = s.find('e').ok_or(std::fmt::Error)?;
        let (mantissa_e, exponent) = s.split_at(e + 1);
        let exponent: i32 = exponent.parse().map_err(|_| std::fmt::Error)?;
        f.write_str(mantissa_e)?;
        write!(f, "{exponent:+03}")
    }
}

impl EncodeLabelValue for GoFloat {
    fn encode(&self, encoder: &mut LabelValueEncoder) -> Result<(), std::fmt::Error> {
        write!(encoder, "{self}")
    }
}

/// Fixed capacity stack buffer for the `{:e}` representation of an `f64`.
#[derive(Default)]
struct SciBuffer {
    bytes: [u8; 32],
    len: usize,
}

impl SciBuffer {
    fn as_str(&self) -> Result<&str, std::fmt::Error> {
        std::str::from_utf8(&self.bytes[..self.len]).map_err(|_| std::fmt::Error)
    }
}

impl Write for SciBuffer {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        let dst = self
            .bytes
            .get_mut(self.len..self.len + s.len())
            .ok_or(std::fmt::Error)?;
        dst.copy_from_slice(s.as_bytes());
        self.len += s.len();
        Ok(())
    }
}

#[cold]
fn format_nonfinite(value: f64) -> &'static str {
    if value.is_nan() {
        "NaN"
    } else if value.is_sign_positive() {
        "+Inf"
    } else {
        "-Inf"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collector::Collector;
    use crate::encoding::py_test_support::{parse_with_python_client, Parser};
    use crate::encoding::text::FLUSH_THRESHOLD;
    use crate::encoding::{DescriptorEncoder as GenericDescriptorEncoder, EncodeMetric};
    use crate::metrics::counter::{ConstCounter, Counter};
    use crate::metrics::exemplar::{CounterWithExemplar, HistogramWithExemplars};
    use crate::metrics::family::Family;
    use crate::metrics::gauge::Gauge;
    use crate::metrics::histogram::{Histogram, NativeHistogramConfig};
    use crate::metrics::info::Info;
    use std::sync::atomic::{AtomicI64, AtomicU32, AtomicU64};

    fn encode_to_string(registry: &Registry) -> String {
        let mut encoded = String::new();
        encode(&mut encoded, registry).unwrap();
        encoded
    }

    #[test]
    fn encode_counter() {
        let mut registry = Registry::default();
        let counter: Counter = Counter::default();
        registry.register("my_counter", "My counter", counter.clone());
        counter.inc_by(1_000_000);

        let float_counter: Counter<f64> = Counter::default();
        registry.register(
            "my_float_counter",
            "My float counter",
            float_counter.clone(),
        );
        float_counter.inc_by(1.5);

        let expected = "# HELP my_counter_total My counter.\n".to_owned()
            + "# TYPE my_counter_total counter\n"
            + "my_counter_total 1000000\n"
            + "# HELP my_float_counter_total My float counter.\n"
            + "# TYPE my_float_counter_total counter\n"
            + "my_float_counter_total 1.5\n";
        let encoded = encode_to_string(&registry);
        assert_eq!(expected, encoded);
        parse_with_python_client(Parser::PrometheusClientParser, &encoded);
    }

    #[test]
    fn encode_counter_with_unit_and_exemplar() {
        let mut registry = Registry::default();
        let counter: CounterWithExemplar<Vec<(String, u64)>> = CounterWithExemplar::default();
        registry.register_with_unit(
            "my_counter",
            "My counter",
            crate::registry::Unit::Seconds,
            counter.clone(),
        );
        counter.inc_by(1, Some(vec![("user_id".to_string(), 42)]), None);

        let expected = "# HELP my_counter_seconds_total My counter.\n".to_owned()
            + "# TYPE my_counter_seconds_total counter\n"
            + "my_counter_seconds_total 1\n";
        let encoded = encode_to_string(&registry);
        assert_eq!(expected, encoded);
        parse_with_python_client(Parser::PrometheusClientParser, &encoded);
    }

    #[test]
    fn encode_gauges() {
        let mut registry = Registry::default();
        let gauge: Gauge = Gauge::default();
        registry.register("my_gauge", "My gauge", gauge.clone());
        gauge.set(-3);

        let float_gauge = Gauge::<f64, std::sync::atomic::AtomicU64>::default();
        registry.register("my_float_gauge", "My float gauge", float_gauge.clone());
        float_gauge.set(0.25);

        let u32_gauge = Gauge::<u32, AtomicU32>::default();
        registry.register("my_u32_gauge", "My u32 gauge", u32_gauge.clone());
        u32_gauge.set(7);

        let u64_gauge = Gauge::<u64, AtomicU64>::default();
        registry.register("my_u64_gauge", "My u64 gauge", u64_gauge.clone());
        u64_gauge.set(0);

        let i64_gauge = Gauge::<i64, AtomicI64>::default();
        registry.register("my_i64_gauge", "My i64 gauge", i64_gauge.clone());
        i64_gauge.set(-1);

        let expected = "# HELP my_gauge My gauge.\n".to_owned()
            + "# TYPE my_gauge gauge\n"
            + "my_gauge -3\n"
            + "# HELP my_float_gauge My float gauge.\n"
            + "# TYPE my_float_gauge gauge\n"
            + "my_float_gauge 0.25\n"
            + "# HELP my_u32_gauge My u32 gauge.\n"
            + "# TYPE my_u32_gauge gauge\n"
            + "my_u32_gauge 7\n"
            + "# HELP my_u64_gauge My u64 gauge.\n"
            + "# TYPE my_u64_gauge gauge\n"
            + "my_u64_gauge 0\n"
            + "# HELP my_i64_gauge My i64 gauge.\n"
            + "# TYPE my_i64_gauge gauge\n"
            + "my_i64_gauge -1\n";
        let encoded = encode_to_string(&registry);
        assert_eq!(expected, encoded);
        parse_with_python_client(Parser::PrometheusClientParser, &encoded);
    }

    #[test]
    fn encode_info() {
        let mut registry =
            Registry::with_labels(vec![(Cow::Borrowed("env"), Cow::Borrowed("prod"))].into_iter());
        let info = Info::new(vec![("os".to_string(), "GNU/linux".to_string())]);
        registry.register("my_info_metric", "My info metric", info);

        let expected = "# HELP my_info_metric_info My info metric.\n".to_owned()
            + "# TYPE my_info_metric_info gauge\n"
            + "my_info_metric_info{env=\"prod\",os=\"GNU/linux\"} 1\n";
        let encoded = encode_to_string(&registry);
        assert_eq!(expected, encoded);
        parse_with_python_client(Parser::PrometheusClientParser, &encoded);
    }

    #[test]
    fn encode_info_with_const_labels_and_empty_label_set() {
        let mut registry =
            Registry::with_labels(vec![(Cow::Borrowed("env"), Cow::Borrowed("prod"))].into_iter());
        let info = Info::new(Vec::<(String, String)>::new());
        registry.register("my_info_metric", "My info metric", info);

        let expected = "# HELP my_info_metric_info My info metric.\n".to_owned()
            + "# TYPE my_info_metric_info gauge\n"
            + "my_info_metric_info{env=\"prod\"} 1\n";
        let encoded = encode_to_string(&registry);
        assert_eq!(expected, encoded);
        parse_with_python_client(Parser::PrometheusClientParser, &encoded);
    }

    #[test]
    fn encode_unknown_collector() {
        #[derive(Debug)]
        struct MyCollector;

        impl Collector for MyCollector {
            fn encode(&self, mut encoder: GenericDescriptorEncoder) -> Result<(), std::fmt::Error> {
                let counter = ConstCounter::new(42u64);
                let metric_encoder = encoder.encode_descriptor(
                    "my_const_counter",
                    "some help",
                    None,
                    counter.metric_type(),
                )?;
                counter.encode(metric_encoder)?;

                let metric_encoder = encoder.encode_descriptor(
                    "my_untyped",
                    "untyped help",
                    None,
                    MetricType::Unknown,
                )?;
                ConstCounter::new(3u64).encode(metric_encoder)?;
                Ok(())
            }
        }

        let mut registry = Registry::default();
        registry.register_collector(Box::new(MyCollector));

        let expected = "# HELP my_const_counter_total some help\n".to_owned()
            + "# TYPE my_const_counter_total counter\n"
            + "my_const_counter_total 42\n"
            + "# HELP my_untyped untyped help\n"
            + "# TYPE my_untyped untyped\n"
            + "my_untyped 3\n";
        let encoded = encode_to_string(&registry);
        assert_eq!(expected, encoded);
        parse_with_python_client(Parser::PrometheusClientParser, &encoded);
    }

    #[test]
    fn encode_special_values() {
        let mut registry = Registry::default();
        let pos_inf = Gauge::<f64, AtomicU64>::default();
        registry.register("pos_inf", "Pos inf", pos_inf.clone());
        pos_inf.set(f64::INFINITY);

        let neg_inf = Gauge::<f64, AtomicU64>::default();
        registry.register("neg_inf", "Neg inf", neg_inf.clone());
        neg_inf.set(f64::NEG_INFINITY);

        let nan = Gauge::<f64, AtomicU64>::default();
        registry.register("nan", "NaN", nan.clone());
        nan.set(f64::NAN);

        let float_counter: Counter<f64> = Counter::default();
        registry.register("inf_counter", "Inf counter", float_counter.clone());
        float_counter.inc_by(f64::INFINITY);

        let big: Counter = Counter::default();
        registry.register("big", "Big", big.clone());
        big.inc_by(9007199254740993);

        let expected = "# HELP pos_inf Pos inf.\n".to_owned()
            + "# TYPE pos_inf gauge\n"
            + "pos_inf +Inf\n"
            + "# HELP neg_inf Neg inf.\n"
            + "# TYPE neg_inf gauge\n"
            + "neg_inf -Inf\n"
            + "# HELP nan NaN.\n"
            + "# TYPE nan gauge\n"
            + "nan NaN\n"
            + "# HELP inf_counter_total Inf counter.\n"
            + "# TYPE inf_counter_total counter\n"
            + "inf_counter_total +Inf\n"
            + "# HELP big_total Big.\n"
            + "# TYPE big_total counter\n"
            + "big_total 9007199254740993\n";
        let encoded = encode_to_string(&registry);
        assert_eq!(expected, encoded);
        parse_with_python_client(Parser::PrometheusClientParser, &encoded);
    }

    #[test]
    fn encode_gauge_float_fixed_values() {
        let mut registry = Registry::default();
        let gauge = Gauge::<f64, AtomicU64>::default();
        registry.register("f64_gauge", "Gauge::<f64, AtomicU64>", gauge.clone());

        gauge.set(0.1 + 0.2);

        let mut encoded = String::new();
        encode(&mut encoded, &registry).unwrap();

        let expected = "# HELP f64_gauge Gauge::<f64, AtomicU64>.\n".to_owned()
            + "# TYPE f64_gauge gauge\n"
            + "f64_gauge 0.30000000000000004\n";

        assert_eq!(expected, encoded);
        parse_with_python_client(Parser::PrometheusClientParser, &encoded);

        gauge.set(0.000001);

        let mut encoded = String::new();
        encode(&mut encoded, &registry).unwrap();

        let expected = "# HELP f64_gauge Gauge::<f64, AtomicU64>.\n".to_owned()
            + "# TYPE f64_gauge gauge\n"
            + "f64_gauge 1e-6\n";

        assert_eq!(expected, encoded);
        parse_with_python_client(Parser::PrometheusClientParser, &encoded);

        gauge.set(10000000000000000.0);

        let mut encoded = String::new();
        encode(&mut encoded, &registry).unwrap();

        let expected = "# HELP f64_gauge Gauge::<f64, AtomicU64>.\n".to_owned()
            + "# TYPE f64_gauge gauge\n"
            + "f64_gauge 1e+16\n";

        assert_eq!(expected, encoded);
        parse_with_python_client(Parser::PrometheusClientParser, &encoded);
    }

    #[test]
    fn omits_created_samples() {
        let created = std::time::SystemTime::now();
        let mut registry = Registry::default();
        let counter: Counter = Counter::default().with_created(created);
        registry.register("my_counter", "My counter", counter);
        let histogram = Histogram::new([1.0]).with_created(created);
        registry.register("my_histogram", "My histogram", histogram);

        let encoded = encode_to_string(&registry);
        assert!(!encoded.contains("_created"));
        parse_with_python_client(Parser::PrometheusClientParser, &encoded);
    }

    #[test]
    fn encode_histogram() {
        let mut registry = Registry::default();
        let histogram = Histogram::new([1.0, 2.5, 1e6]);
        registry.register("my_histogram", "My histogram", histogram.clone());
        histogram.observe(1.0);
        histogram.observe(2_000_000.0);

        let expected = "# HELP my_histogram My histogram.\n".to_owned()
            + "# TYPE my_histogram histogram\n"
            + "my_histogram_bucket{le=\"1\"} 1\n"
            + "my_histogram_bucket{le=\"2.5\"} 1\n"
            + "my_histogram_bucket{le=\"1e+06\"} 1\n"
            + "my_histogram_bucket{le=\"+Inf\"} 2\n"
            + "my_histogram_sum 2000001.0\n"
            + "my_histogram_count 2\n";
        let encoded = encode_to_string(&registry);
        assert_eq!(expected, encoded);
        parse_with_python_client(Parser::PrometheusClientParser, &encoded);
    }

    type HistogramFamily =
        Family<Vec<(String, String)>, HistogramWithExemplars<Vec<(String, u64)>>>;

    fn register_histogram_family(registry: &mut Registry) -> HistogramFamily {
        let family = HistogramFamily::new_with_constructor(|| {
            HistogramWithExemplars::new([0.5].into_iter())
        });
        registry.register("my_histogram_family", "My histogram family", family.clone());
        family
    }

    fn get_label_set() -> Vec<(String, String)> {
        vec![("method".to_string(), "GET".to_string())]
    }

    fn post_500_label_set() -> Vec<(String, String)> {
        vec![
            ("method".to_string(), "POST".to_string()),
            ("status".to_string(), "500".to_string()),
        ]
    }

    /// Asserts `encoded == prefix + <blocks in some order>`. Needed because
    /// `Family` iterates a `HashMap`, so the order of label sets is unspecified.
    fn assert_encoded_with_blocks_in_any_order(encoded: &str, prefix: &str, blocks: &[&str]) {
        let mut rest = encoded
            .strip_prefix(prefix)
            .unwrap_or_else(|| panic!("expected prefix:\n{prefix}\ngot:\n{encoded}"))
            .to_owned();
        for block in blocks {
            assert!(
                rest.contains(block),
                "missing block:\n{block}\nin:\n{encoded}"
            );
            rest = rest.replacen(block, "", 1);
        }
        assert!(rest.is_empty(), "unexpected trailing output:\n{rest}");
    }

    #[test]
    fn encode_histogram_without_observations() {
        let mut registry = Registry::default();
        let histogram = HistogramWithExemplars::<Vec<(String, u64)>>::new([0.5].into_iter());
        registry.register("my_histogram", "My histogram", histogram.clone());

        let family = register_histogram_family(&mut registry);
        drop(family.get_or_create(&get_label_set()));
        drop(family.get_or_create(&post_500_label_set()));

        let prefix = "# HELP my_histogram My histogram.\n".to_owned()
            + "# TYPE my_histogram histogram\n"
            + "my_histogram_bucket{le=\"0.5\"} 0\n"
            + "my_histogram_bucket{le=\"+Inf\"} 0\n"
            + "my_histogram_sum 0.0\n"
            + "my_histogram_count 0\n"
            + "# HELP my_histogram_family My histogram family.\n"
            + "# TYPE my_histogram_family histogram\n";
        let get_block = "my_histogram_family_bucket{method=\"GET\",le=\"0.5\"} 0\n".to_owned()
            + "my_histogram_family_bucket{method=\"GET\",le=\"+Inf\"} 0\n"
            + "my_histogram_family_sum{method=\"GET\"} 0.0\n"
            + "my_histogram_family_count{method=\"GET\"} 0\n";
        let post_block = "my_histogram_family_bucket{method=\"POST\",status=\"500\",le=\"0.5\"} 0\n"
            .to_owned()
            + "my_histogram_family_bucket{method=\"POST\",status=\"500\",le=\"+Inf\"} 0\n"
            + "my_histogram_family_sum{method=\"POST\",status=\"500\"} 0.0\n"
            + "my_histogram_family_count{method=\"POST\",status=\"500\"} 0\n";

        let encoded = encode_to_string(&registry);
        assert_encoded_with_blocks_in_any_order(&encoded, &prefix, &[&get_block, &post_block]);
        parse_with_python_client(Parser::PrometheusClientParser, &encoded);
    }

    #[test]
    fn encode_histogram_drops_exemplars() {
        let mut registry = Registry::default();
        let histogram = HistogramWithExemplars::new([0.5].into_iter());
        registry.register("my_histogram", "My histogram", histogram.clone());
        histogram.observe(0.25, Some(vec![("user_id".to_string(), 42u64)]), None);

        let family = register_histogram_family(&mut registry);
        family.get_or_create(&get_label_set()).observe(
            0.25,
            Some(vec![("user_id".to_string(), 42)]),
            None,
        );
        family.get_or_create(&post_500_label_set()).observe(
            0.75,
            Some(vec![("user_id".to_string(), 7)]),
            None,
        );

        let prefix = "# HELP my_histogram My histogram.\n".to_owned()
            + "# TYPE my_histogram histogram\n"
            + "my_histogram_bucket{le=\"0.5\"} 1\n"
            + "my_histogram_bucket{le=\"+Inf\"} 1\n"
            + "my_histogram_sum 0.25\n"
            + "my_histogram_count 1\n"
            + "# HELP my_histogram_family My histogram family.\n"
            + "# TYPE my_histogram_family histogram\n";
        let get_block = "my_histogram_family_bucket{method=\"GET\",le=\"0.5\"} 1\n".to_owned()
            + "my_histogram_family_bucket{method=\"GET\",le=\"+Inf\"} 1\n"
            + "my_histogram_family_sum{method=\"GET\"} 0.25\n"
            + "my_histogram_family_count{method=\"GET\"} 1\n";
        let post_block = "my_histogram_family_bucket{method=\"POST\",status=\"500\",le=\"0.5\"} 0\n"
            .to_owned()
            + "my_histogram_family_bucket{method=\"POST\",status=\"500\",le=\"+Inf\"} 1\n"
            + "my_histogram_family_sum{method=\"POST\",status=\"500\"} 0.75\n"
            + "my_histogram_family_count{method=\"POST\",status=\"500\"} 1\n";

        let encoded = encode_to_string(&registry);
        assert_encoded_with_blocks_in_any_order(&encoded, &prefix, &[&get_block, &post_block]);
        parse_with_python_client(Parser::PrometheusClientParser, &encoded);
    }

    #[test]
    fn encode_native_histograms() {
        let mut registry = Registry::default();
        let native_only = Histogram::new_native(NativeHistogramConfig::default());
        registry.register("native_only", "Native only", native_only.clone());
        native_only.observe(3.0);

        let native_and_classic =
            Histogram::new_classic_and_native([1.0], NativeHistogramConfig::default());
        registry.register(
            "native_and_classic",
            "Native and classic",
            native_and_classic.clone(),
        );
        native_and_classic.observe(0.5);

        let expected = "# HELP native_only Native only.\n".to_owned()
            + "# TYPE native_only histogram\n"
            + "native_only_bucket{le=\"+Inf\"} 1\n"
            + "native_only_sum 3.0\n"
            + "native_only_count 1\n"
            + "# HELP native_and_classic Native and classic.\n"
            + "# TYPE native_and_classic histogram\n"
            + "native_and_classic_bucket{le=\"1\"} 1\n"
            + "native_and_classic_bucket{le=\"+Inf\"} 1\n"
            + "native_and_classic_sum 0.5\n"
            + "native_and_classic_count 1\n";
        let encoded = encode_to_string(&registry);
        assert_eq!(expected, encoded);
        parse_with_python_client(Parser::PrometheusClientParser, &encoded);
    }

    #[test]
    fn encode_family_with_const_labels_and_prefix() {
        let mut registry = Registry::default();
        let sub_registry = registry
            .sub_registry_with_prefix("my_prefix")
            .sub_registry_with_label((Cow::Borrowed("region"), Cow::Borrowed("eu")));

        let counters = Family::<Vec<(String, String)>, Counter>::default();
        sub_registry.register("my_counter_family", "My counter family", counters.clone());
        counters
            .get_or_create(&vec![
                ("method".to_string(), "GET".to_string()),
                ("status".to_string(), "200".to_string()),
            ])
            .inc();

        let histograms = Family::<Vec<(String, String)>, Histogram>::new_with_constructor(|| {
            Histogram::new([1.0])
        });
        sub_registry.register(
            "my_histogram_family",
            "My histogram family",
            histograms.clone(),
        );
        histograms
            .get_or_create(&vec![("method".to_string(), "GET".to_string())])
            .observe(0.5);

        let expected = "# HELP my_prefix_my_counter_family_total My counter family.\n".to_owned()
            + "# TYPE my_prefix_my_counter_family_total counter\n"
            + "my_prefix_my_counter_family_total{region=\"eu\",method=\"GET\",status=\"200\"} 1\n"
            + "# HELP my_prefix_my_histogram_family My histogram family.\n"
            + "# TYPE my_prefix_my_histogram_family histogram\n"
            + "my_prefix_my_histogram_family_bucket{region=\"eu\",method=\"GET\",le=\"1\"} 1\n"
            + "my_prefix_my_histogram_family_bucket{region=\"eu\",method=\"GET\",le=\"+Inf\"} 1\n"
            + "my_prefix_my_histogram_family_sum{region=\"eu\",method=\"GET\"} 0.5\n"
            + "my_prefix_my_histogram_family_count{region=\"eu\",method=\"GET\"} 1\n";
        let encoded = encode_to_string(&registry);
        assert_eq!(expected, encoded);
        parse_with_python_client(Parser::PrometheusClientParser, &encoded);
    }

    #[test]
    fn encode_histogram_with_const_and_escaped_family_labels() {
        let mut registry = Registry::default();
        let sub_registry =
            registry.sub_registry_with_label((Cow::Borrowed("region"), Cow::Borrowed("eu")));
        let histograms = Family::<Vec<(String, String)>, Histogram>::new_with_constructor(|| {
            Histogram::new([1.0])
        });
        sub_registry.register("my_histogram", "My histogram", histograms.clone());
        histograms
            .get_or_create(&vec![("path".to_string(), "a\"b\\c\nd".to_string())])
            .observe(2.0);

        let labels = r#"region="eu",path="a\"b\\c\nd""#;
        let expected = "# HELP my_histogram My histogram.\n".to_owned()
            + "# TYPE my_histogram histogram\n"
            + &format!("my_histogram_bucket{{{labels},le=\"1\"}} 0\n")
            + &format!("my_histogram_bucket{{{labels},le=\"+Inf\"}} 1\n")
            + &format!("my_histogram_sum{{{labels}}} 2.0\n")
            + &format!("my_histogram_count{{{labels}}} 1\n");
        let encoded = encode_to_string(&registry);
        assert_eq!(expected, encoded);
        parse_with_python_client(Parser::PrometheusClientParser, &encoded);
    }

    #[test]
    fn encode_consecutive_histograms_with_different_labels() {
        let mut registry = Registry::default();
        let first = Histogram::new([1.0]);
        registry
            .sub_registry_with_label((Cow::Borrowed("a"), Cow::Borrowed("1")))
            .register("first", "First", first.clone());
        let second = Histogram::new([1.0]);
        registry
            .sub_registry_with_label((Cow::Borrowed("b"), Cow::Borrowed("2")))
            .register("second", "Second", second.clone());
        let third = Histogram::new([1.0]);
        registry.register("third", "Third", third.clone());
        first.observe(0.5);
        second.observe(0.5);
        third.observe(0.5);

        let expected = "# HELP third Third.\n".to_owned()
            + "# TYPE third histogram\n"
            + "third_bucket{le=\"1\"} 1\n"
            + "third_bucket{le=\"+Inf\"} 1\n"
            + "third_sum 0.5\n"
            + "third_count 1\n"
            + "# HELP first First.\n"
            + "# TYPE first histogram\n"
            + "first_bucket{a=\"1\",le=\"1\"} 1\n"
            + "first_bucket{a=\"1\",le=\"+Inf\"} 1\n"
            + "first_sum{a=\"1\"} 0.5\n"
            + "first_count{a=\"1\"} 1\n"
            + "# HELP second Second.\n"
            + "# TYPE second histogram\n"
            + "second_bucket{b=\"2\",le=\"1\"} 1\n"
            + "second_bucket{b=\"2\",le=\"+Inf\"} 1\n"
            + "second_sum{b=\"2\"} 0.5\n"
            + "second_count{b=\"2\"} 1\n";
        let encoded = encode_to_string(&registry);
        assert_eq!(expected, encoded);
        parse_with_python_client(Parser::PrometheusClientParser, &encoded);
    }

    #[test]
    fn encode_family_with_empty_label_set() {
        let mut registry = Registry::default();
        let family = Family::<Vec<(String, String)>, Counter>::default();
        registry.register("my_counter", "My counter", family.clone());
        family.get_or_create(&vec![]).inc();

        let expected = "# HELP my_counter_total My counter.\n".to_owned()
            + "# TYPE my_counter_total counter\n"
            + "my_counter_total 1\n";
        let encoded = encode_to_string(&registry);
        assert_eq!(expected, encoded);
        parse_with_python_client(Parser::PrometheusClientParser, &encoded);
    }

    #[test]
    fn encode_omits_empty_family() {
        let mut registry = Registry::default();
        let family = Family::<Vec<(String, String)>, Counter>::default();
        registry.register("my_counter", "My counter", family);

        assert_eq!("", encode_to_string(&registry));
    }

    #[test]
    fn encode_flushes_large_output_in_chunks() {
        /// Writer recording each `write_str` call separately.
        #[derive(Default)]
        struct ChunkRecorder(Vec<String>);

        impl Write for ChunkRecorder {
            fn write_str(&mut self, s: &str) -> std::fmt::Result {
                self.0.push(s.to_owned());
                Ok(())
            }
        }

        let mut registry = Registry::default();
        for i in 0..200 {
            let family = Family::<Vec<(String, String)>, Counter>::default();
            registry.register(format!("my_counter_{i}"), "My counter", family.clone());
            for j in 0..10 {
                family
                    .get_or_create(&vec![("label".to_string(), j.to_string())])
                    .inc();
            }
        }

        let expected = encode_to_string(&registry);
        assert!(expected.len() > 2 * FLUSH_THRESHOLD);

        let mut recorder = ChunkRecorder::default();
        encode(&mut recorder, &registry).unwrap();

        // The output is flushed in multiple chunks of at least
        // `FLUSH_THRESHOLD` bytes (except for the trailing remainder), and the
        // concatenation matches.
        let (tail, chunks) = recorder.0.split_last().unwrap();
        assert!(chunks.len() > 1);
        assert!(chunks.iter().all(|chunk| chunk.len() >= FLUSH_THRESHOLD));
        assert!(tail.len() < FLUSH_THRESHOLD);
        assert_eq!(recorder.0.concat(), expected);

        parse_with_python_client(Parser::PrometheusClientParser, &expected);
    }

    #[test]
    fn encode_escapes_help_and_label_values() {
        let mut registry = Registry::default();
        let family = Family::<Vec<(String, String)>, Gauge>::default();
        registry.register(
            "my_gauge",
            "Help with \\ backslash, \"quotes\" and\nnewline",
            family.clone(),
        );
        family
            .get_or_create(&vec![(
                "path".to_string(),
                "C:\\dir \"quoted\"\nnext".to_string(),
            )])
            .set(2);

        let expected = "# HELP my_gauge Help with \\\\ backslash, \"quotes\" and\\nnewline.\n"
            .to_owned()
            + "# TYPE my_gauge gauge\n"
            + "my_gauge{path=\"C:\\\\dir \\\"quoted\\\"\\nnext\"} 2\n";
        let encoded = encode_to_string(&registry);
        assert_eq!(expected, encoded);
        parse_with_python_client(Parser::PrometheusClientParser, &encoded);
    }

    #[test]
    fn go_float_matches_go() {
        // Expected values generated with Go 1.26 via
        // `strconv.FormatFloat(v, 'g', -1, 64)`, except for `-0.0`, which
        // client_golang's expfmt writes as `0`.
        let cases: &[(f64, &str)] = &[
            (0.0, "0"),
            (-0.0, "0"),
            (1.0, "1"),
            (-1.0, "-1"),
            (2.5, "2.5"),
            (0.1, "0.1"),
            (0.25, "0.25"),
            (0.0001, "0.0001"),
            (0.0003, "0.0003"),
            (0.00001, "1e-05"),
            (1e-7, "1e-07"),
            (1.5e-7, "1.5e-07"),
            (99999.0, "99999"),
            (100000.0, "100000"),
            (999999.0, "999999"),
            (1e6, "1e+06"),
            (-1e6, "-1e+06"),
            (1234567.0, "1.234567e+06"),
            (123456789.0, "1.23456789e+08"),
            (-123.456, "-123.456"),
            (1.0 / 3.0, "0.3333333333333333"),
            (0.1 + 0.2, "0.30000000000000004"),
            (1e15, "1e+15"),
            (1e21, "1e+21"),
            (1e22, "1e+22"),
            (1e300, "1e+300"),
            (9007199254740992.0, "9.007199254740992e+15"),
            (f64::MAX, "1.7976931348623157e+308"),
            (f64::MIN_POSITIVE, "2.2250738585072014e-308"),
            (5e-324, "5e-324"),
            (f64::INFINITY, "+Inf"),
            (f64::NEG_INFINITY, "-Inf"),
            (f64::NAN, "NaN"),
            // Neighbors of the plain/exponent notation boundaries.
            (
                f64::from_bits(1e-4f64.to_bits() - 1),
                "9.999999999999999e-05",
            ),
            (999999.9999999999, "999999.9999999999"),
        ];
        for (v, expected) in cases {
            assert_eq!(*expected, GoFloat(*v).to_string(), "for {v:?}");
        }
    }

    #[test]
    fn go_float_matches_go_exponential_buckets() {
        // `exponential_buckets(1.0, 2.0, 25)`
        let exponential = [
            "1",
            "2",
            "4",
            "8",
            "16",
            "32",
            "64",
            "128",
            "256",
            "512",
            "1024",
            "2048",
            "4096",
            "8192",
            "16384",
            "32768",
            "65536",
            "131072",
            "262144",
            "524288",
            "1.048576e+06",
            "2.097152e+06",
            "4.194304e+06",
            "8.388608e+06",
            "1.6777216e+07",
        ];
        for (v, expected) in
            crate::metrics::histogram::exponential_buckets(1.0, 2.0, 25).zip(exponential)
        {
            assert_eq!(expected, GoFloat(v).to_string(), "for {v:?}");
        }
    }

    #[test]
    fn go_float_matches_go_linear_buckets() {
        // `linear_buckets(0.005, 0.005, 10)`, accumulated rounding error must be
        // preserved exactly as Go would print it.
        let linear = [
            "0.005",
            "0.01",
            "0.015",
            "0.02",
            "0.025",
            "0.030000000000000002",
            "0.034999999999999996",
            "0.04",
            "0.045",
            "0.049999999999999996",
        ];
        for (v, expected) in crate::metrics::histogram::linear_buckets(0.005, 0.005, 10).zip(linear)
        {
            assert_eq!(expected, GoFloat(v).to_string(), "for {v:?}");
        }
    }
}
