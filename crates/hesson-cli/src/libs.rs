//! The library that is written in Hesson. `hesson-web` includes this file too.
pub const PRELUDE: &str = include_str!("../../hesson-std/src/prelude.hsn");
pub const SPEC: &str = include_str!("../../hesson-std/src/spec.hsn");
/// Libraries that come with `hsn`: `require "json"`
pub const LIBS: &[(&str, &str)] = &[
    ("json", include_str!("../../hesson-std/src/json.hsn")),
    ("http", include_str!("../../hesson-std/src/http.hsn")),
    ("csv", include_str!("../../hesson-std/src/csv.hsn")),
    ("date", include_str!("../../hesson-std/src/date.hsn")),
    ("fileutils", include_str!("../../hesson-std/src/fileutils.hsn")),
    ("logger", include_str!("../../hesson-std/src/logger.hsn")),
    ("open3", include_str!("../../hesson-std/src/open3.hsn")),
    ("optparse", include_str!("../../hesson-std/src/optparse.hsn")),
    // For `hsn build --ruby`, which adds it itself
    ("ruby", include_str!("../../hesson-std/src/ruby.hsn")),
];
/// Loaded when a program has a regular expression in it, without `require`
pub const REGEXP: &str = include_str!("../../hesson-std/src/regexp.hsn");
