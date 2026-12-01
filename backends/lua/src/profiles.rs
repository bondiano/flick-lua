//! The host profiles an environment `lua/<platform>` selects, as the files
//! of `profiles/` record them with their evidence; a test keeps this table
//! equal to those files.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProfileKind {
    Pinned,
    CustomHost,
}

pub(crate) struct HostProfile {
    /// The platform of the environment `lua/<platform>`.
    pub platform: &'static str,
    /// The client or release the profile pins, for messages.
    pub title: &'static str,
    /// Exact pinned host build version string (from `profiles/<id>.toml`).
    pub build: &'static str,
    /// World of Warcraft `.toc` `## Interface:` number, when targeting World of Warcraft.
    pub interface: Option<u32>,
    /// The profile file, `profiles/<id>.toml`.
    pub id: &'static str,
    /// Full pinned build/version string (e.g., `12.1.5.70961`, `11.5`).
    pub version: &'static str,
    /// Short release version string (e.g., `12.1.5`, `11.5`).
    pub short_version: &'static str,
    /// The dialects the host runs.
    pub dialects: &'static [&'static str],
    /// Whether the host runs `LuaJIT`, with its `jit` library and FFI.
    pub luajit: bool,
    /// Whether a chunk can `require` a module.
    pub require: bool,
    /// Whether a host callback can leave work suspended to resume later.
    pub suspension: bool,
    /// Global roots the host has only with a `LuaJIT` dialect or
    /// capability: the root and the tag it needs.
    pub needs: &'static [(&'static str, &'static str)],
    /// Every global path the host defines, one per line.
    pub api: &'static str,
    /// Whether this profile is a built-in pinned host or an opted-in `[host]` package.
    pub kind: ProfileKind,
}

pub(crate) const PROFILES: &[HostProfile] = &[
    HostProfile {
        platform: "love",
        title: "LÖVE 11.5",
        build: "nixpkgs 0bb2eedc20e4739f29e8045034f2828ad7054f8f love 11.5, linked to LuaJIT 2.1.1785763465",
        interface: None,
        id: "love-11.5",
        version: "11.5",
        short_version: "11.5",
        dialects: &["lua51", "luajit"],
        luajit: true,
        require: true,
        suspension: true,
        needs: &[("bit", "luajit"), ("jit", "jit")],
        api: include_str!("../profiles/api/love-11.5.txt"),
        kind: ProfileKind::Pinned,
    },
    HostProfile {
        platform: "wow-forever",
        title: "World of Warcraft: Forever 1.60.1.71037",
        build: "1.60.1.71037",
        interface: Some(16001),
        id: "wow-forever",
        version: "1.60.1.71037",
        short_version: "1.60.1",
        dialects: &["lua51"],
        luajit: false,
        require: false,
        suspension: false,
        needs: &[],
        api: include_str!("../profiles/api/wow-forever.txt"),
        kind: ProfileKind::Pinned,
    },
    HostProfile {
        platform: "wow-retail",
        title: "World of Warcraft Retail 12.1.5.70961",
        build: "12.1.5.70961",
        interface: Some(120_105),
        id: "wow-retail",
        version: "12.1.5.70961",
        short_version: "12.1.5",
        dialects: &["lua51"],
        luajit: false,
        require: false,
        suspension: false,
        needs: &[],
        api: include_str!("../profiles/api/wow-retail.txt"),
        kind: ProfileKind::Pinned,
    },
];

static CUSTOM_LUA51_PROFILE: HostProfile = HostProfile {
    platform: "custom",
    title: "Custom Lua 5.1 / Luau host",
    build: "lua-5.1",
    interface: None,
    id: "lua-5.1",
    version: "5.1.5",
    short_version: "5.1",
    dialects: &["lua51"],
    luajit: false,
    require: true,
    suspension: true,
    needs: &[],
    api: include_str!("../profiles/api/lua-5.1.txt"),
    kind: ProfileKind::CustomHost,
};

static CUSTOM_LUAJIT_PROFILE: HostProfile = HostProfile {
    platform: "custom",
    title: "Custom LuaJIT 2.1 host",
    build: "luajit-2.1",
    interface: None,
    id: "luajit-2.1",
    version: "2.1",
    short_version: "2.1",
    dialects: &["lua51", "luajit"],
    luajit: true,
    require: true,
    suspension: true,
    needs: &[("bit", "luajit"), ("jit", "jit")],
    api: include_str!("../profiles/api/luajit-2.1.txt"),
    kind: ProfileKind::CustomHost,
};

pub(crate) fn find(platform: &str) -> Option<&'static HostProfile> {
    PROFILES.iter().find(|p| p.platform == platform)
}

/// Resolves either a built-in pinned [`HostProfile`] or an opted-in custom
/// `[host]` package profile (`custom-host` tag or `[target.lua] custom-host = true`).
pub(crate) fn resolve(request: &flick_backend::BuildRequest) -> Option<&'static HostProfile> {
    if let Some(builtin) = find(&request.target.environment.platform) {
        return Some(builtin);
    }
    let opted_in = request.target.host_package.is_some()
        && (request.target.tags.iter().any(|t| t == "custom-host")
            || request
                .target
                .options
                .iter()
                .any(|o| o.key == "custom-host" && o.value == "true"));
    if !opted_in {
        return None;
    }
    if request.target.tags.iter().any(|t| t == "luajit") {
        Some(&CUSTOM_LUAJIT_PROFILE)
    } else {
        Some(&CUSTOM_LUA51_PROFILE)
    }
}

impl HostProfile {
    /// Whether the API snapshot defines the global path `name`.
    pub fn defines(&self, name: &str) -> bool {
        self.kind == ProfileKind::CustomHost || self.api.lines().any(|line| line == name)
    }

    pub const fn is_custom_host(&self) -> bool {
        matches!(self.kind, ProfileKind::CustomHost)
    }

    /// Whether this profile targets a World of Warcraft addon host.
    pub fn is_wow(&self) -> bool {
        self.interface.is_some()
    }
}

/// A dialect a `dialect` tag selects, with the compile-time limits of its
/// VM as `profiles/<id>.toml` records them; a test keeps the two equal.
pub(crate) struct Dialect {
    /// The tag of the `dialect` axis.
    pub tag: &'static str,
    /// The profile file, `profiles/<id>.toml`.
    pub id: &'static str,
    /// The VM, for messages.
    pub title: &'static str,
    /// The most locals a function has in scope at once (`max-locals`).
    pub max_locals: usize,
    /// The most upvalues one function captures (`max-upvalues`).
    pub max_upvalues: usize,
    /// The most constants of one function (`max-constants`): of every kind
    /// together, or with `constants_by_kind` of each kind apart.
    pub max_constants: usize,
    /// Whether numbers and the other constants are counted apart, as
    /// `LuaJIT` does (`limits-observed`).
    pub constants_by_kind: bool,
    /// A function's frame holds fewer registers than this (`max-registers`).
    pub max_registers: usize,
    /// The registers a call takes besides its arguments: the callee, and
    /// on `LuaJIT` the frame link (`limits-observed`: a call after one local
    /// fails at `max_registers - 1 - call_slots` arguments).
    pub call_slots: usize,
    /// Whether a `-0.0` literal keeps its sign (`negative-zero-literal`).
    pub negative_zero: bool,
    /// Every global path the plain interpreter defines, one per line.
    pub api: &'static str,
}

impl Dialect {
    /// Whether the plain interpreter's API snapshot defines the global path `name`.
    pub fn defines(&self, name: &str) -> bool {
        self.api.lines().any(|line| line == name)
    }
}

pub(crate) const DIALECTS: &[Dialect] = &[
    Dialect {
        tag: "lua51",
        id: "lua-5.1",
        title: "Lua 5.1.5",
        max_locals: 200,
        max_upvalues: 60,
        max_constants: 262_143,
        constants_by_kind: false,
        max_registers: 250,
        call_slots: 1,
        negative_zero: false,
        api: include_str!("../profiles/api/lua-5.1.txt"),
    },
    Dialect {
        tag: "luajit",
        id: "luajit-2.1",
        title: "LuaJIT 2.1",
        max_locals: 200,
        max_upvalues: 60,
        max_constants: 65_536,
        constants_by_kind: true,
        max_registers: 250,
        call_slots: 2,
        negative_zero: true,
        api: include_str!("../profiles/api/luajit-2.1.txt"),
    },
];

/// The dialect of the tag `luajit`, or of `lua51` without it.
pub(crate) fn dialect(tags: &[String]) -> &'static Dialect {
    let tag = if tags.iter().any(|t| t == "luajit") {
        "luajit"
    } else {
        "lua51"
    };
    DIALECTS
        .iter()
        .find(|d| d.tag == tag)
        .unwrap_or(&DIALECTS[0])
}
