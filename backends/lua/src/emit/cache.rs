//! Deterministic optimization cache and cache-key derivation for `flick/lua`.
//!
//! Cache keys commit to every input that can change lowering or optimization
//! validity:
//! - Target module IR bodies AND all transitively reached imported bodies;
//! - Resolved typeclass evidence / dictionaries (`ItemKind::Instance`, `dicts`,
//!   `dict_constraints`);
//! - Backend, IR, Lua kernel, and runtime/value ABI versions;
//! - Dialect (`lua51` / `luajit`), host profile (`wow-retail` / `wow-forever` /
//!   `love`), and exact host/dialect API snapshot digest;
//! - Build profile (`debug` / `release`), numeric policy (`negative_zero`,
//!   `ffi` exact 64-bit ints, `jit`, numeric options), and relevant target options.
//!
//! Failure/retry paths are strictly bounded via `max_retries_per_key`.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt::{self, Debug, Write as _};

use flick_backend::{BuildRequest, Profile};
use flick_backend_support::opt::eval::EvalCounters;
use flick_backend_support::reach;
use flick_ir::{Item, ItemKind, Program};

use super::Target;
use super::artifacts::KERNEL_CHUNKS;
use crate::profiles::{Dialect, HostProfile};
use crate::reach::Reached;

const BACKEND_VERSION: &str = "flick/lua@0.1.0";
const KERNEL_ABI_VERSION: &str = "flick.kernel@0.1.0";
const VALUE_ABI_VERSION: &str = "flickrt@0.2.0:lua-value-abi@0.1.0";

/// Complete, domain-separated inputs to a deterministic optimization [`CacheKey`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CacheKeyInputs {
    pub module: String,
    pub ir_body_digest: String,
    pub imported_bodies_digest: String,
    pub resolved_evidence_digest: String,
    pub backend_version: String,
    pub ir_version: String,
    pub kernel_version: String,
    pub abi_version: String,
    pub dialect: String,
    pub host_profile: String,
    pub host_api_snapshot_digest: String,
    pub build_profile: String,
    pub numeric_policy: String,
    pub relevant_options: Vec<(String, String)>,
}

/// Opaque deterministic SHA-256 hex digest identifying one cache entry.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct CacheKey(pub String);

impl CacheKey {
    /// Computes the canonical domain-separated SHA-256 key for `inputs`.
    pub(crate) fn compute(inputs: &CacheKeyInputs) -> Self {
        let mut h = Sha256::new();
        h.update_field("flick-lua-opt-cache-v1", &inputs.module);
        h.update_field("ir_body", &inputs.ir_body_digest);
        h.update_field("imported_bodies", &inputs.imported_bodies_digest);
        h.update_field("resolved_evidence", &inputs.resolved_evidence_digest);
        h.update_field("backend_version", &inputs.backend_version);
        h.update_field("ir_version", &inputs.ir_version);
        h.update_field("kernel_version", &inputs.kernel_version);
        h.update_field("abi_version", &inputs.abi_version);
        h.update_field("dialect", &inputs.dialect);
        h.update_field("host_profile", &inputs.host_profile);
        h.update_field("host_api_snapshot", &inputs.host_api_snapshot_digest);
        h.update_field("build_profile", &inputs.build_profile);
        h.update_field("numeric_policy", &inputs.numeric_policy);
        let mut sorted_opts = inputs.relevant_options.clone();
        sorted_opts.sort();
        for (k, v) in &sorted_opts {
            h.update_field("opt_k", k);
            h.update_field("opt_v", v);
        }
        Self(h.finish_hex())
    }
}

/// Precomputed build-wide digests shared across every module in one build so
/// large multi-module builds never re-hash kernel chunks, host API snapshots,
/// or reached instance dictionaries per module.
pub(crate) struct BuildCacheContext {
    pub kernel_version: String,
    pub host_api_snapshot_digest: String,
    pub reached_instances_digest: String,
    pub numeric_policy: String,
    pub relevant_options: Vec<(String, String)>,
    pub dialect_id: String,
    pub host_profile: String,
    pub build_profile: String,
    item_index: BTreeMap<(String, String), (usize, usize)>,
    item_digests: BTreeMap<(usize, usize), String>,
}

impl BuildCacheContext {
    pub(crate) fn new(
        program: &Program,
        reached: &Reached,
        request: &BuildRequest,
        dialect: &'static Dialect,
        profile: Option<&'static HostProfile>,
        target_name: &str,
    ) -> Self {
        let mut kernel_hasher = Sha256::new();
        kernel_hasher.update_field("kernel_abi", KERNEL_ABI_VERSION);
        for &(name, src) in KERNEL_CHUNKS {
            kernel_hasher.update_field(name, src);
        }

        let mut api_hasher = Sha256::new();
        api_hasher.update_field("dialect_api", dialect.api);
        if let Some(p) = profile {
            api_hasher.update_field("profile_api", p.api);
            api_hasher.update_field("profile_build", p.build);
        }

        let mut inst_hasher = Sha256::new();
        let mut item_index = BTreeMap::new();
        for &(mi, ii) in reached.keys() {
            let m = &program.modules[mi];
            let item = &m.items[ii];
            for def in reach::defined(item) {
                item_index.insert((m.name.clone(), def), (mi, ii));
            }
            if matches!(&item.kind, ItemKind::Instance { .. }) {
                inst_hasher.update_debug(&m.name, &item.kind);
            }
        }

        let has_ffi = request.target.tags.iter().any(|t| t == "ffi");
        let has_jit = request.target.tags.iter().any(|t| t == "jit");
        let numeric_policy = format!(
            "ieee754:neg0={}:ffi64={}:jit={}",
            dialect.negative_zero, has_ffi, has_jit
        );

        let mut relevant_options: Vec<(String, String)> = request
            .target
            .options
            .iter()
            .filter(|o| {
                o.key.starts_with("option.")
                    && !matches!(
                        o.key.as_str(),
                        "option.addon-title"
                            | "option.addon-notes"
                            | "option.addon-author"
                            | "option.title"
                    )
            })
            .map(|o| (o.key.clone(), o.value.clone()))
            .collect();
        relevant_options.sort();

        Self {
            kernel_version: kernel_hasher.finish_hex(),
            host_api_snapshot_digest: api_hasher.finish_hex(),
            reached_instances_digest: inst_hasher.finish_hex(),
            numeric_policy,
            relevant_options,
            dialect_id: dialect.id.to_owned(),
            host_profile: profile.map_or_else(|| target_name.to_owned(), |p| p.id.to_owned()),
            build_profile: match request.target.profile {
                Profile::Debug => "debug".to_owned(),
                Profile::Release => "release".to_owned(),
            },
            item_index,
            item_digests: BTreeMap::new(),
        }
    }

    /// Computes [`CacheKeyInputs`] for `module_idx` in linear time over its own
    /// items and directly referenced imported items.
    pub(crate) fn inputs_for_module(
        &mut self,
        program: &Program,
        module_idx: usize,
        order: &[usize],
    ) -> CacheKeyInputs {
        let module = &program.modules[module_idx];
        let mut own_hasher = Sha256::new();
        let mut evidence_hasher = Sha256::new();
        evidence_hasher.update_field("reached_instances", &self.reached_instances_digest);
        let mut imported_refs: BTreeSet<(usize, usize)> = BTreeSet::new();

        for &item_idx in order {
            let item = &module.items[item_idx];
            own_hasher.update_debug("item", &item.kind);
            if let ItemKind::Instance { info, methods } = &item.kind {
                evidence_hasher.update_debug("instance", &(info, methods));
            }
            if let ItemKind::Value {
                name,
                dicts,
                dict_constraints,
                ..
            } = &item.kind
            {
                evidence_hasher.update_debug("value_dicts", &(name, dicts, dict_constraints));
            }
            let mut uses = Vec::new();
            reach::uses(item, &mut uses);
            for (um, un) in uses {
                if um != module.name
                    && let Some(&loc) = self.item_index.get(&(um, un))
                {
                    imported_refs.insert(loc);
                }
            }
        }

        let mut imported_hasher = Sha256::new();
        for (mi, ii) in imported_refs {
            let m = &program.modules[mi];
            let digest = self.item_digests.entry((mi, ii)).or_insert_with(|| {
                let mut h = Sha256::new();
                h.update_debug(&m.name, &m.items[ii].kind);
                h.finish_hex()
            });
            imported_hasher.update_field(&m.name, digest);
        }

        CacheKeyInputs {
            module: module.name.clone(),
            ir_body_digest: own_hasher.finish_hex(),
            imported_bodies_digest: imported_hasher.finish_hex(),
            resolved_evidence_digest: evidence_hasher.finish_hex(),
            backend_version: BACKEND_VERSION.to_owned(),
            ir_version: program.ir_version.clone(),
            kernel_version: self.kernel_version.clone(),
            abi_version: VALUE_ABI_VERSION.to_owned(),
            dialect: self.dialect_id.clone(),
            host_profile: self.host_profile.clone(),
            host_api_snapshot_digest: self.host_api_snapshot_digest.clone(),
            build_profile: self.build_profile.clone(),
            numeric_policy: self.numeric_policy.clone(),
            relevant_options: self.relevant_options.clone(),
        }
    }
}

impl CacheKeyInputs {
    /// Derives exact cache-key inputs for `module_idx` from the full build context.
    #[allow(dead_code)]
    pub(crate) fn from_build(
        program: &Program,
        module_idx: usize,
        order: &[usize],
        reached: &Reached,
        request: &BuildRequest,
        target: &Target<'_>,
        profile: Option<&'static HostProfile>,
    ) -> Self {
        let mut ctx = BuildCacheContext::new(
            program,
            reached,
            request,
            target.dialect,
            profile,
            target.name,
        );
        ctx.inputs_for_module(program, module_idx, order)
    }
}

/// Cached outcome for a deterministic Lua module/call optimization pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CachedOutcome {
    pub slots_reused: usize,
    pub outlined_helpers: usize,
    pub split_chunks: usize,
    pub peak_locals: usize,
    pub peak_registers: usize,
}

/// Cached IR-level optimization result for one module, keyed by [`CacheKey`].
#[derive(Debug, Clone)]
pub(crate) struct CachedIrModule {
    pub items: Vec<Item>,
    pub eval_counters: EvalCounters,
    pub projections_lowered: usize,
}

/// Bounded deterministic optimization cache with capped failure/retry tracking.
#[derive(Debug, Clone)]
pub(crate) struct OptimizationCache {
    max_entries: usize,
    max_retries_per_key: usize,
    entries: BTreeMap<CacheKey, CachedOutcome>,
    order: VecDeque<CacheKey>,
    ir_entries: BTreeMap<CacheKey, CachedIrModule>,
    ir_order: VecDeque<CacheKey>,
    failures: BTreeMap<CacheKey, usize>,
}

impl Default for OptimizationCache {
    fn default() -> Self {
        Self::new(256, 2)
    }
}

impl OptimizationCache {
    pub(crate) fn new(max_entries: usize, max_retries_per_key: usize) -> Self {
        Self {
            max_entries: max_entries.max(1),
            max_retries_per_key,
            entries: BTreeMap::new(),
            order: VecDeque::new(),
            ir_entries: BTreeMap::new(),
            ir_order: VecDeque::new(),
            failures: BTreeMap::new(),
        }
    }

    pub(crate) fn get(&self, key: &CacheKey) -> Option<&CachedOutcome> {
        self.entries.get(key)
    }

    pub(crate) fn insert(&mut self, key: CacheKey, outcome: CachedOutcome) {
        if !self.entries.contains_key(&key) {
            while self.entries.len() >= self.max_entries {
                if let Some(oldest) = self.order.pop_front() {
                    self.entries.remove(&oldest);
                } else {
                    break;
                }
            }
            self.order.push_back(key.clone());
        }
        self.entries.insert(key, outcome);
    }

    pub(crate) fn get_ir(&self, key: &CacheKey) -> Option<&CachedIrModule> {
        self.ir_entries.get(key)
    }

    pub(crate) fn insert_ir(&mut self, key: CacheKey, module: CachedIrModule) {
        if !self.ir_entries.contains_key(&key) {
            while self.ir_entries.len() >= self.max_entries {
                if let Some(oldest) = self.ir_order.pop_front() {
                    self.ir_entries.remove(&oldest);
                } else {
                    break;
                }
            }
            self.ir_order.push_back(key.clone());
        }
        self.ir_entries.insert(key, module);
    }

    /// Records a bounded optimization failure/retry attempt for `key` and returns
    /// whether further retries are still allowed.
    pub(crate) fn record_failure(&mut self, key: &CacheKey) -> bool {
        let count = self.failures.entry(key.clone()).or_insert(0);
        *count = count.saturating_add(1);
        *count < self.max_retries_per_key
    }

    /// True if `key` has not exhausted its bounded retry budget.
    pub(crate) fn should_retry(&self, key: &CacheKey) -> bool {
        self.failures.get(key).copied().unwrap_or(0) < self.max_retries_per_key
    }

    #[allow(dead_code)]
    pub(crate) fn failure_count(&self, key: &CacheKey) -> usize {
        self.failures.get(key).copied().unwrap_or(0)
    }
}

struct Sha256Writer<'a>(&'a mut Sha256);

impl fmt::Write for Sha256Writer<'_> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.0.update(s.as_bytes());
        Ok(())
    }
}

/// Compact, pure-Rust FIPS 180-4 SHA-256 implementation for deterministic
/// cross-platform cache keys without extra crate dependencies.
pub(crate) struct Sha256 {
    state: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_len: u64,
}

const K256: [u32; 64] = [
    0x428a_2f98,
    0x7137_4491,
    0xb5c0_fbcf,
    0xe9b5_dba5,
    0x3956_c25b,
    0x59f1_11f1,
    0x923f_82a4,
    0xab1c_5ed5,
    0xd807_aa98,
    0x1283_5b01,
    0x2431_85be,
    0x550c_7dc3,
    0x72be_5d74,
    0x80de_b1fe,
    0x9bdc_06a7,
    0xc19b_f174,
    0xe49b_69c1,
    0xefbe_4786,
    0x0fc1_9dc6,
    0x240c_a1cc,
    0x2de9_2c6f,
    0x4a74_84aa,
    0x5cb0_a9dc,
    0x76f9_88da,
    0x983e_5152,
    0xa831_c66d,
    0xb003_27c8,
    0xbf59_7fc7,
    0xc6e0_0bf3,
    0xd5a7_9147,
    0x06ca_6351,
    0x1429_2967,
    0x27b7_0a85,
    0x2e1b_2138,
    0x4d2c_6dfc,
    0x5338_0d13,
    0x650a_7354,
    0x766a_0abb,
    0x81c2_c92e,
    0x9272_2c85,
    0xa2bf_e8a1,
    0xa81a_664b,
    0xc24b_8b70,
    0xc76c_51a3,
    0xd192_e819,
    0xd699_0624,
    0xf40e_3585,
    0x106a_a070,
    0x19a4_c116,
    0x1e37_6c08,
    0x2748_774c,
    0x34b0_bcb5,
    0x391c_0cb3,
    0x4ed8_aa4a,
    0x5b9c_ca4f,
    0x682e_6ff3,
    0x748f_82ee,
    0x78a5_636f,
    0x84c8_7814,
    0x8cc7_0208,
    0x90be_fffa,
    0xa450_6ceb,
    0xbef9_a3f7,
    0xc671_78f2,
];

impl Sha256 {
    pub(crate) fn new() -> Self {
        Self {
            state: [
                0x6a09_e667,
                0xbb67_ae85,
                0x3c6e_f372,
                0xa54f_f53a,
                0x510e_527f,
                0x9b05_688c,
                0x1f83_d9ab,
                0x5be0_cd19,
            ],
            buf: [0; 64],
            buf_len: 0,
            total_len: 0,
        }
    }

    pub(crate) fn update_field(&mut self, tag: &str, value: &str) {
        self.update(&(tag.len() as u64).to_le_bytes());
        self.update(tag.as_bytes());
        self.update(&(value.len() as u64).to_le_bytes());
        self.update(value.as_bytes());
    }

    pub(crate) fn update_debug<T: Debug>(&mut self, tag: &str, value: &T) {
        self.update(&(tag.len() as u64).to_le_bytes());
        self.update(tag.as_bytes());
        let mut w = Sha256Writer(self);
        let _ = write!(w, "{value:?}");
        self.update(&[0xff]);
    }

    pub(crate) fn update(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);
        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let block = self.buf;
                self.compress(&block);
                self.buf_len = 0;
            }
        }
        while data.len() >= 64 {
            let mut block = [0u8; 64];
            block.copy_from_slice(&data[..64]);
            self.compress(&block);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    pub(crate) fn finish_hex(mut self) -> String {
        let bit_len = self.total_len.wrapping_mul(8);
        self.update(&[0x80]);
        while self.buf_len != 56 {
            self.update(&[0x00]);
        }
        self.update(&bit_len.to_be_bytes());
        let mut hex = String::with_capacity(64);
        for word in self.state {
            let _ = write!(hex, "{word:08x}");
        }
        hex
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut sched = [0u32; 64];
        for (i, slot) in sched[..16].iter_mut().enumerate() {
            let offset = i * 4;
            *slot = u32::from_be_bytes([
                block[offset],
                block[offset + 1],
                block[offset + 2],
                block[offset + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = sched[i - 15].rotate_right(7)
                ^ sched[i - 15].rotate_right(18)
                ^ (sched[i - 15] >> 3);
            let s1 = sched[i - 2].rotate_right(17)
                ^ sched[i - 2].rotate_right(19)
                ^ (sched[i - 2] >> 10);
            sched[i] = sched[i - 16]
                .wrapping_add(s0)
                .wrapping_add(sched[i - 7])
                .wrapping_add(s1);
        }
        let mut st = self.state;
        for (round, &k_word) in K256.iter().enumerate() {
            let s1 = st[4].rotate_right(6) ^ st[4].rotate_right(11) ^ st[4].rotate_right(25);
            let ch = (st[4] & st[5]) ^ ((!st[4]) & st[6]);
            let temp1 = st[7]
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(k_word)
                .wrapping_add(sched[round]);
            let s0 = st[0].rotate_right(2) ^ st[0].rotate_right(13) ^ st[0].rotate_right(22);
            let maj = (st[0] & st[1]) ^ (st[0] & st[2]) ^ (st[1] & st[2]);
            let temp2 = s0.wrapping_add(maj);
            st[7] = st[6];
            st[6] = st[5];
            st[5] = st[4];
            st[4] = st[3].wrapping_add(temp1);
            st[3] = st[2];
            st[2] = st[1];
            st[1] = st[0];
            st[0] = temp1.wrapping_add(temp2);
        }
        for (dst, add) in self.state.iter_mut().zip(st) {
            *dst = dst.wrapping_add(add);
        }
    }
}
