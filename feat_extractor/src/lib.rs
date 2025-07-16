use log::{debug, info};
use regex::Regex;
use rich_crate::{MaintenanceStatus, Markup, RichCrateVersion};
use semver::VersionReq;
use std::sync::LazyLock as Lazy;
use util::{
    CowAscii, FxHashMap as HashMap, FxHashSet as HashSet, SmolStr
};

pub mod clippy_codes;
pub mod stopwords;

pub mod wlita;
pub mod keywords;
pub use keywords::*;

/// ignore these as keywords
pub(crate) static IDENT_STOPWORDS: Lazy<HashSet<&str>> = Lazy::new(|| [
    "ref", "name", "entry", "iter", "new", "test", "self", "this", "struct", "vec", "string", "str", "raw", "ptr", "pos", "len",
    "u8", "f32", "f64", "u32", "usize", "impls", "impl", "bool", "cow", "count", "fmt", "borrow", "none", "delegate", "void",
    "max", "map", "tests", "build", "panic", "id", "print", "help", "usage", "main", "output", "do", "args", "cb", "callback", "function",
    "extern", "ext", "result", "res", "err", "assert", "assert-eq", "error", "mut", "try", "bench", "add", "remove", "boxed", "box", "slice", "safe", "unsafe", "start", "run",
    "next", "reason", "source", "value", "values", "demo", "mod", "match", "fn", "common", "inner", "assign", "vec", "neg", "mul", "sub", "add",
    "saturating", "check", "copy", "checked", "wrapping", "invert", "size", "err", "ok", "uninit", "init", "message", "data", "static", "total", "sum",
    "unwind", "skip", "expand", "buffer", "buf", "exhaustive", "open", "close", "fix", "enumerate", "extend", "extended", "unchecked",
    "const", "update", "full", "normal", "override", "type", "kind", "cmp", "issue", "null", "unknown", "list", "feature", "filter",
    "handle", "enabled", "maximum", "minimum", "refs", "parent", "child", "children", "hint", "forget", "underlying", "util", "utils",
    "old", "move", "insert", "apply", "all", "any", "newtype", "wrapper", "advanced", "call", "clone", "boolean", "returns", "recent",
    "internal", "private", "unwrap", "let", "wrong", "nested", "empty", "example", "start", "end", "nonexhaustive", "opts", "prelude",
    "default", "enabled", "rust", "after", "done", "partial-ord", "out", "pub", "structs", "struct", "usize", "extern", "assert",
    "equals", "two", "plus", "four", "options", "types", "last", "number", "selection", "writer", "int", "float", "base", "gets",
    "timeout", "curr", "prev", "rev", "spawn", "first", "off", "global", "and", "or", "not", "true", "false", "id", "op", "added",
    "removed", "checks", "multi", "derive", "lifetime", "state", "let", "mut", "self", "mode", "module", "func", "msrv", "mod", "res", "ok",
    "apply", "idx", "x", "y", "z", "unchecked", "unsafe", "create", "println", "done", "strongly", "replace", "internal", "best",
    "check", "faster", "fast", "starting", "skip", "pre", "results", "config", "conf", "configure", "configuration", "getting", "access",
    "disabled", "enabled", "assert_eq", "eq", "ne", "lt", "drop", "panicking", "std", "a", "essential", "extracts", "takes", "single",
    "begin", "finish", "actual", "bufread", "destination", "source", "each", "downcast", "endpoint", "resolve", "params", "resource",
    "ty", "inp", "cause", "reinterpret", "trait", "extra", "n", "ex", "sty", "deprecated", "unimplemented",
    ].into_iter().collect());

pub(crate) static STOPWORDS: Lazy<HashSet<&str>> = Lazy::new(|| [
    "a", "sys", "ffi", "placeholder", "app", "loops", "master", "library", "rs", "deref",
    "accidentally", "additional", "adds", "against", "all", "allow", "allows", "hopefully",
    "already", "also", "alternative", "always", "an", "and", "any", "appropriate",
    "arbitrary", "are", "as", "at", "available", "based", "be", "because", "been",
    "both", "but", "by", "can", "certain", "changes", "comes", "contains", "core", "cost",
    "crate", "crates.io", "current", "currently", "custom", "dependencies", "others",
    "dependency", "developers", "do", "don't", "e.g", "easily", "easy", "either",
    "enables", "etc", "even", "every", "example", "examples", "features", "feel",
    "files", "for", "from", "fully", "function", "get", "given", "had", "has",
    "have", "here", "if", "implementing", "implements", "in", "includes", "invalid",
    "including", "incurring", "installation", "interested", "into", "is", "it",
    "it's", "its", "itself", "just", "known", "large", "later", "library", "another",
    "license", "lightweight", "like", "made", "main", "make", "makes", "many", "repeated",
    "may", "me", "means", "method", "minimal", "mit", "more", "mostly", "much", "calls",
    "need", "needed", "never", "new", "no", "noop", "not", "of", "on", "one", "either",
    "only", "or", "other", "over", "plausible", "please", "possible", "program",
    "provides", "put", "readme", "release", "runs", "rust", "rust's", "same", "let",
    "see", "selected", "should", "similar", "simple", "simply", "since", "small", "so",
    "some", "specific", "still", "stuff", "such", "take", "than", "that", "the", "requirements",
    "their", "them", "then", "there", "therefore", "these", "they", "things",
    "this", "those", "to", "todo", "too", "travis", "two", "under", "us", "unofficial",
    "usable", "use", "used", "useful", "using", "usage", "v1", "v2", "v3", "v4", "various",
    "very", "via", "want", "way", "well", "we'll", "what", "when", "where", "which",
    "while", "will", "wip", "with", "without", "working", "works", "writing", "essentials",
    "written", "yet", "you", "your", "build status", "meritbadge", "common", "during",
    "file was generated", "easy to use", "blazingly fast", "built with rust", "fixme",
    "visitor", "visit", "pure-rust", "evenly", "maybe", "off", "peculiar", "supported",
    "within", "misc", "outside", "description", "github-issue", "wanted", "hence", "undefined",
    "needs", "created", "previous", "initialized", "prior", "won-t", "don-t", "msrv",
    "ambiguous", "matches", "rust-lang", "how", "however", "provided", "return", "most",
    "instead", "along", "consisting", "correctly", "vs", "few", "uses", "does", "hello",
    "dont", "doesnt", "thus", "super-easy", "would", "thanks", "our", "goes", "hello-world",
    "must", "cannot", "another", "unwrap", "thank", "yourself", "implementations", "was",
    "resulting", "ok-res", "management", "synonym", "alternative", "unwraps", "changing",
    "guaranteed", "similarly", "carefully", "whether", "magical", "refers", "terse", "nicer",
    "skipped", "outcome", "visiting", "forces", "how", "we", "demand", "declaring", "advanced",
    "exposing", "writes", "choice", "partially", "limitation", "simplification", "beyond",
    "loading", "results", "doesnt","disabled", "pretty", "smaller", "enough", "purposes",
    "doesn", "separate", "youll", "wont", "faster", "absence", "means", "potential", "building",
    "wasnt", "whose", "essentially", "desired", "until", "originally", "around", "easier",
    "being", "creating", "underlying", "seeking", "reduced", "popular", "public", "internal",
    "external", "extern", "detailed", "resources", "about", "crates", "special",
    "successfully", "note", "implement", "convenience", "between", "internally", "particular",
    ].into_iter().collect());

static DEPRECATED_DESC_REGEX: Lazy<Regex> = Lazy::new(|| {
    Regex::new("(?i)^deprecated|^please use `gix-|(?:this |the |^)(?:crate|package|tool|project|this|it) (?:was|has been|is) (?:renamed|abandoned|deprecated)|^obsolete|^unsafe and deprecated|^crate is abandoned|^abandoned|^(?:temp crate )?do not use|^an empty crate|^discontinued|^very early wip|^(?:crate )?renamed to |this is a dummy (?:crate|package)|no longer developed\\.|please don'?t use$|deprecated$|deprecated in favou?r|project is deprecated").unwrap()
});

static DEPRECATED_README_REGEX: Lazy<Regex> = Lazy::new(|| {
    Regex::new("(?i)this (?:is )?(?:a )?(?:project|crate) (?:that )(?:is|has(?: been)?) (?:now)?deprecated in favou?r of|this crate has been deprecated|this crate is no longer used.*and is deprecated").unwrap()
});

/// Returns reason
#[must_use]
pub fn is_deprecated(k: &RichCrateVersion) -> Option<&'static str> {
    if k.version().contains("deprecated") {
        return Some("version");
    }
    if k.maintenance() == MaintenanceStatus::Deprecated {
        return Some("Cargo.toml badge");
    }
    if k.repository().and_then(|r| r.url_owner_name()).is_some_and(|r| r == "rust-lang-deprecated") {
        return Some("deprecated-repo");
    }

    if let Some(desc) = k.description() {
        let desc = desc.trim_matches(|c: char| !c.is_ascii_alphabetic());

        if DEPRECATED_DESC_REGEX.is_match(desc) {
            return Some("description-deprecated");
        }
        let is_unmaintained =
            desc.starts_with("unmaintained ") ||
            desc.contains("no longer maintained") ||
            desc.starts_with("temporary fork") ||
            desc.starts_with("unfinished") ||
            desc.starts_with("an unfinished") ||
            desc.starts_with("unmaintained! ");
        if is_unmaintained {
            return Some("description-unmaintained");
        }
    }
    if let ok @ Some(_) = is_squatspam(k) {
        info!("Marked as spam {ok:?}");
        return ok;
    }
    if let Some(readme) = k.readme() {
        let text = readme.raw_markup_source();
        let text = text.get(..1000).unwrap_or(text);
        if (text.contains("deprecated") || text.contains("DEPRECATED"))
            && (DEPRECATED_README_REGEX.is_match(text) ||
                text.contains(&format!("{} is now deprecated in favour", k.short_name().as_ascii_lowercase())) ||
                text.contains(&format!("{} is deprecated", k.short_name().as_ascii_lowercase()))) {
                return Some("readme-depr");
            }
    }
    if let Ok(req) = k.version().parse()
        && is_deprecated_requirement(k.short_name(), &req) {
            return Some("known-bad-crate");
        }
    None
}

/// `is_deprecated_requirement` is alredy checked before that
#[must_use]
pub fn is_bad_dependency(name: &str, _requirement: &VersionReq) -> bool {
    match name {
        "owning_ref" => true, // unsound, unmaintained
        "autotools" => true, // tens of thousands of unreviewable lines of code are a supply chain risk: CVE-2024-3094
        // fundamentally unsound
        "str-concat" => true,
        "extprim" => true, // does not compile due to const_fn unstable feature
        "traitobject" | "unsafe-any" => true, // vulnerable
        "typemap" => true, // 2015
        "bitcoin" => true, // this will lower ranking of crates using it (please stop using PoW)
        "rustfmt" | "clippy" => true, // rustup
        _ => false,
    }
}

#[must_use]
pub fn is_deprecated_requirement(name: &str, requirement: &VersionReq) -> bool {
    let bad_ahash = "0.7.8".parse().unwrap();
    let v02 = "0.2.99".parse().unwrap();
    let v01 = "0.1.99".parse().unwrap();
    let v4 = "4.99.99".parse().unwrap();
    match name {
        "futures" | "opengl32-sys" | "uuid-sys" if requirement.matches(&v01) => true,
        "time" | "tokio" | "winapi" | "winmm-sys" | "secur32-sys" if requirement.matches(&v01) || requirement.matches(&v02) => true,
        "ahash" if requirement.matches(&bad_ahash) => true,
        "nom" if requirement.matches(&v4) => true, // future-incompat problem
        "rustc-serialize" | "rmp-serialize" | "gcc" | "rustc-benchmarks" | "rust-crypto" |
        "flate2-crc" | "complex" | "simple_stats" | "concurrent" | "feed" |
        "isatty" | "thread-scoped" | "target_build_utils" | "chan" | "chan-signal" |
        "glsl-to-spirv" => true,
        // futures 0.1
        "futures-preview" | "futures-tls" | "tokio-process" | "futures-mio" | "futures-channel-preview" | "futures-core-preview" |
        "tokio-io" | "tokio-timer" | "tokio-sync" | "tokio-codec" | "futures-stable" | "futures-async-runtime" | "futures01" | "futures-sink-preview" |
        "tokio-executor" | "tokio-reactor" | "tokio-signal" | "tokio-core" | "futures-cpupool" | "futures-util-preview" |
        "tokio-compat" | "tokio-async-await" | "tokio-serde-json" | "tokio-udp" | "tokio-service" | "tokio-fs" |
        "tokio-threadpool" | "tokio-tcp" | "tokio-current-thread" | "tokio-uds" => true,
        // uses old winapi
        "user32-sys" | "shell32-sys" | "advapi32-sys" | "gdi32-sys" | "ole32-sys" | "ws2_32-sys" | "kernel32-sys" | "userenv-sys" => true,
        // uses the newest windows api, still deprecated :)
        "winrt" => true,
        // renamed
        "hyprland-workspaces" => true,
        "hdrsample" => true,
        "ordermap" => true,
        "istat" => true,
        "sifis-generate" => true,
        "rustworkx-core" => true, // renamed
        // in stdlib
        "insideout" | "file" | "ref_slice" | "matches" => true,
        "serde_derive_internals" | "serde_codegen_internals" | "serde_macros" | "serde_codegen" => true,
        "twoway" => true,
        // says so in the readme
        "fast-xml" => true,
        "instant" => true,
        "rusty_v8" => true,
        "auto_uds" => true,
        "bv2av" => true,
        "interpolate_idents" => true,
        "puroro-protobuf-compiled" => true,
        "cetkaik_core" => true,
        "block-modes" => true,
        "surfman-chains-api" => true,
        "proto_schema_plugin" => true,
        "svgdom" => true,
        "proto_deno" => true,
        "dinghy" => true,
        "rpsl-parser" => true,
        "lzf" => true,
        "battlesearch" => true,
        "coord" => true,
        "rand_os" => true,
        "windows_macros" => true,
        "fast-modulo" => true,
        "spawn-editor" => true,
        "cranelift-faerie" => true,
        "wasmer-deploy-client-cli" => true,
        "dbz-lib" => true,
        "darktoken" => true,
        "try" => true,
        "axum-debug" => true,
        "aws-smithy-client" => true,
        "typename_derive" => true,
        "typename" => true,
        "tauri-mobile" => true,
        "triton_grow" => true,
        "parser-combinators" => true,
        "stream-cipher" | "block-cipher" | "error-chain" | "ansi_term" | "failure" | "failure_derive" => true, // dead
        "jujutsu-lib" | "jujutsu" | "public_items" => true,
        _ => false,
    }
}

#[must_use]
pub fn is_autopublished(k: &RichCrateVersion) -> bool {
    let d = k.description().unwrap_or_default();
    let name = k.short_name();

    if d.starts_with("Automatically published ") || d.starts_with("Google Cloud Client Libraries for Rust ") || d.ends_with(" generated by tonic-build")
    || name.starts_with("rustc-ap-") || d.starts_with("generated REST API bindings")
    || d.starts_with("The automatically generated types derived from")
    || d.starts_with("A complete library to interact with ")
    || d.starts_with("A Google APIs client library generated by tonic-build")
    || name.starts_with("drone-stm32-map") || name.starts_with("drone-nrf-map-") || name.starts_with("googleapis-tonic-")
    || name.starts_with("ra-ap-") {
        return true;
    }

    if k.keywords().iter().any(|k| matches!(k.as_str(), "yy-thunks" | "rustc-auto-publish")) {
        return true;
    }

    name.starts_with("huaweicloud-sdk-") || name.starts_with("googleapis-tonic-google-") || name.starts_with("huawei-cloud-api-definitions")
}

#[must_use]
pub fn is_squatspam_partial(version: &str, description: Option<&str>) -> Option<&'static str> {
    if version.contains("reserved") || version.contains("placeholder") {
        return Some("reserved-version");
    }
    if let Some(desc) = description {
        if desc == "A short description of my package" || desc == "A fun game where you guess what number the computer has chosen" {
            return Some("hello-world");
        }
        if is_reserved_boilerplate_text(desc) {
            return Some("reserved-description");
        }
    }
    None
}

/// Returns reason why
#[must_use]
pub fn is_squatspam(k: &RichCrateVersion) -> Option<&'static str> {
    if k.is_spam() {
        return Some("marked as spam");
    }
    let mut authors = k.authors();
    let first_author = authors.next();
    let multiple_authors = authors.next().is_some();
    if !multiple_authors && first_author.is_some_and(|a| a.name.as_deref() == Some("...")) {
        return Some("spam-author"); // spam by mahkoh
    }
    if let Some(reason) = is_squatspam_partial(k.version(), k.description()) {
        return Some(reason);
    }
    if let Some(readme) = k.readme() {
        match &readme.markup {
            Markup::Html(s) | Markup::Markdown(s) | Markup::AsciiDoc(s) | Markup::Rst(s) => {
                if is_reserved_boilerplate_text(s) {
                    return Some("reserved-readme");
                }
            },
        }
    }

    if let Some(l) = k.lib_file() {
        if l.trim_start().is_empty() && k.bin_file().is_none() {
            // sys crates don't need Rust source
            if !k.is_sys() {
                return Some("lib.rs junk");
            }
        }

        let hash = blake3::hash(l.as_bytes());
        let hash = hash.as_bytes();
        debug!("hashed lib.rs {hash:02x?}");
        if [
            [0xc9,0x37,0x4f,0x1e,0xa1,0x30,0x27,0xf6,0xe1,0xd5,0x4e,0xbd,0x98,0xab,0x71,0x5e,0xf0,0xf6,0xc6,0x38,0x84,0xbb,0xda,0x6c,0x2f,0x46,0xf5,0x25,0xc1,0x9d,0x1b,0x7b],
            [0x07,0xbc,0x44,0x9b,0xb2,0x62,0x3d,0xd1,0x8f,0x80,0xf4,0x1a,0xb0,0xa1,0xf8,0xd5,0x50,0x87,0x4a,0xe5,0xd0,0x2b,0xa2,0x9d,0x69,0xc2,0x40,0x27,0x11,0x3d,0x1e,0x4b],
            [0x25,0x80,0x23,0x73,0x7f,0xc5,0x1a,0xfb,0x32,0xfa,0x96,0xe7,0x53,0xbc,0x5d,0x7d,0xd6,0xcf,0x53,0x58,0x5a,0xec,0x10,0x0b,0x63,0x16,0xad,0x07,0x7e,0x91,0x30,0x9e],
            [0x5b,0x49,0xda,0x51,0x4c,0x3f,0x8f,0x34,0x1a,0x82,0xbd,0x94,0x45,0xd3,0x3d,0x5b,0x23,0x77,0x54,0x9b,0xb3,0x5f,0x63,0x58,0x77,0x6f,0x94,0x5f,0x3a,0xa0,0x7f,0xfc],
            [0x94,0x0a,0x22,0x83,0x8e,0x3b,0x0a,0xb0,0x5a,0xdd,0xf1,0xa6,0x3e,0xc6,0x24,0xfe,0x52,0x5e,0x25,0xf9,0xa7,0x74,0xc0,0x78,0x0e,0xd2,0x57,0x26,0x7c,0x1b,0x94,0x4d],
            [0xad,0x7d,0x56,0x3f,0x13,0x8f,0x96,0x04,0xbe,0xce,0x74,0xd7,0xf3,0x6d,0xc0,0x9a,0x03,0x2d,0xed,0x6d,0x31,0x96,0xbf,0xb1,0xfa,0x3f,0x29,0x37,0x2b,0x0a,0xcf,0x4b],
            [0xb8,0x68,0xa0,0x68,0x43,0xcd,0x43,0x7a,0x58,0xe0,0xf6,0x6f,0x75,0x1b,0xcb,0x3b,0xc9,0x34,0x36,0xc1,0xb4,0xc2,0xe7,0x76,0x2d,0x56,0x26,0xfc,0xe3,0x73,0x42,0x90],
            [0xbe,0xc2,0xe5,0xb4,0x19,0xef,0x46,0x60,0x6c,0xea,0x0a,0x74,0x57,0x7f,0x36,0x0c,0xaa,0xb5,0xb9,0x2d,0x23,0x59,0x71,0x60,0x41,0xe2,0x96,0x85,0xc4,0x92,0x20,0x23],
            [0xd5,0x94,0xd3,0x46,0x5d,0x20,0x3f,0x1d,0xc6,0x96,0x03,0x22,0xc9,0xf2,0xe9,0xa3,0xcc,0xdc,0x91,0xdf,0xc7,0x58,0xb2,0xc7,0x7d,0xa8,0xb7,0xa9,0xd6,0x16,0xb4,0xab],
        ].iter().any(move |h| hash == h) {
            return Some("lib.rs junk");
        }
    }

    if let Some(l) = k.bin_file() {
        let hash = blake3::hash(l.as_bytes());
        let hash = hash.as_bytes();
        debug!("hashed main.rs {hash:02x?}");
        if *hash == [0xfb,0x5c,0xe9,0xdc,0xd7,0x94,0x90,0xba,0x25,0xa7,0x00,0x04,0x07,0x0b,0x11,0xe6,0x2e,0x7f,0xca,0x85,0xc1,0xf6,0x50,0xcb,0x44,0x3e,0x4d,0xd0,0x45,0xbc,0x9f,0xd9] {
            return Some("main.rs junk");
        }
    }

    None
}

fn is_reserved_boilerplate_text(desc: &str) -> bool {
    let desc = &*desc.trim_matches(|c: char| !c.is_ascii_alphabetic()).as_ascii_lowercase();
    let desc2 = desc.trim_start_matches("this crate ")
        .trim_start_matches("is being ")
        .trim_start_matches("is ")
        .trim_start_matches("has been ")
        .trim_start_matches("has ")
        .trim_start_matches("a ").trim_start();
    desc.contains("this crate is a placeholder") ||
        desc.contains("reserving this crate") ||
        desc.contains("reserving this crate") ||
        desc.contains("crate is a placeholder for the future") ||
        desc.contains("only to reserve the name") ||
        desc.contains("crate is currently a placeholder") ||
        desc.contains("this crate has been retired") ||
        desc.contains(" if you want this crate name") ||
        desc.contains("want to use this name") ||
        desc.contains("this is a dummy package") ||
        desc.contains("if you would like to use this crate name, please contact") ||
        desc.starts_with("parked for future use") ||
        desc.starts_with("reserving this crate name for") ||
        desc.starts_with("contact me if you want this name") ||
        desc.starts_with("unused crate name") ||
        desc.starts_with("more coming soon") ||
        desc.starts_with("short description of your package") ||
        desc.starts_with("unused. contact me") ||
        desc.starts_with("fun game where you guess what number the computer has chosen") ||
        desc.starts_with("crate name not in use") ||
        desc.starts_with("if you want to use this crate name, please contact ") ||
        desc.contains("if you want this name, please contact me") ||
        desc.contains("i consent to the transfer of this crate to the ") ||
        desc2.starts_with("reserved crate ") ||
        desc.contains("this crate is reserved ") ||
        desc == "name available" ||
        desc == "a library for modeling artistic concepts" ||
        desc2 == "coming soon" ||
        desc2 == "more coming soon" ||
        desc2 == "reserved" ||
        desc2 == "parked" ||
        desc2 == "crate name reserved" ||
        desc2.starts_with("reserved for future use") ||
        desc2.starts_with("placeholder") ||
        desc.ends_with(" placeholder") ||
        desc.ends_with(" reserved for use") ||
        desc2.starts_with("dummy crate") ||
        desc2.starts_with("available for ownership transfer") ||
        desc2.starts_with("reserved, for") ||
        desc2.starts_with("crate name reserved for") ||
        desc2.starts_with("wip: reserved") ||
        desc2.starts_with("placeholder") ||
        desc2.starts_with("reserved coming") ||
        desc2.starts_with("empty crate") ||
        desc2.starts_with("an empty crate") ||
        desc2.starts_with("reserved for ") ||
        desc2.starts_with("stub to squat") ||
        desc2.starts_with("claiming it before someone") ||
        desc2.starts_with("reserved name") ||
        desc2.starts_with("reserved package") ||
        desc2.starts_with("reserve the name")
}

#[test]
fn depr_text() {
    for txt in [
        "abandoned. Some text later.",
        "an empty crate. Some text later.",
        "Bar! deprecated",
        "Bar! please dont use",
        "crate is abandoned. Some text later.",
        "crate renamed to . Some text later.",
        "deprecated. Some text later.",
        "discontinued. Some text later.",
        "do not use. Some text later.",
        "Foo. deprecated in favor",
        "Foo. No longer developed. ",
        "Foo. project is deprecated",
        "Foo. this crate has been abandoned",
        "Foo. this crate is abandoned",
        "Foo. this is a dummy package",
        "Foo. this tool is abandoned",
        "obsolete. Some text later.",
        "Please use `gix-. Some text later.",
        "renamed to . Some text later.",
        "temp crate do not use. Some text later.",
        "this crate is deprecated. Some text later.",
        "this crate was renamed. Some text later.",
        "this package was renamed. Some text later.",
        "unsafe and deprecated. Some text later.",
        "very early wip. Some text later.",
    ] {
        assert!(DEPRECATED_DESC_REGEX.is_match(txt), "{txt}");
    }
}
