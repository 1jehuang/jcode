use super::*;

/// Maximum in-memory RENDER_CACHE entries (metadata only, not images).
///
/// Each entry is just `(hash, profile) -> (path, width, height)` (well under a
/// few hundred bytes), so this can be generous. It must comfortably exceed the
/// number of inline screenshots a single transcript can accumulate: the
/// inline-image scroll path looks images up here by id on the hot path
/// (`get_cached_diagram_in_memory`), and an eviction forces a re-materialize
/// (decode + cache-file write) round trip the next time that image scrolls into
/// view, which shows up as a scroll hitch on screenshot-heavy sessions.
pub(super) const RENDER_CACHE_MAX: usize = 512;
/// Reuse a cached PNG only if it's at least this fraction of requested width.
/// This avoids visibly blurry upscaling after terminal/pane resizes.
pub(super) const CACHE_WIDTH_MATCH_PERCENT: u32 = 85;
/// Quantize requested Mermaid render widths so tiny pane-width changes, like a
/// 1-cell scrollbar reservation, reuse the same cold render/cache entry.
pub(super) const RENDER_WIDTH_BUCKET_CELLS: u32 = 4;
/// Form caps one SVG at 64 KiB. A resize or a new pane aspect can reuse it
/// without retaining the evaluator's arena or rerunning the layout search.
/// At 32 entries the total payload is bounded by 2 MiB.
pub(super) const LAYOUT_CACHE_MAX: usize = 32;

/// Mermaid rendering cache
pub(super) struct MermaidCache {
    /// Map from content hash to rendered PNG info
    pub(super) entries: HashMap<(u64, RenderProfile), CachedDiagram>,
    /// Insertion order for LRU eviction
    pub(super) order: VecDeque<(u64, RenderProfile)>,
    /// Cache directory
    pub(super) cache_dir: PathBuf,
    /// Largest requested width for which disk discovery found no satisfying
    /// rendition. This preserves the zero-I/O steady-state fallback for uploads
    /// while allowing a pane expansion to discover an already-rendered wider PNG
    /// exactly once. A later insert clears the memo for that content hash.
    pub(super) width_miss_floor: HashMap<u64, u32>,
}

#[derive(Clone)]
pub(super) struct CachedDiagram {
    pub(super) path: PathBuf,
    pub(super) width: u32,
    pub(super) height: u32,
}

impl CachedDiagram {
    fn matches_width(&self, hash: u64, min_width: Option<u32>) -> bool {
        // A tall diagram fits by height. Its actual PNG can be much narrower
        // than the requested box. Use the same width bucket as disk discovery
        // instead of evicting and rediscovering it on every redraw.
        cached_width_satisfies(self.width, min_width)
            || parse_cache_filename(&self.path).is_some_and(|(file_hash, target, _)| {
                file_hash == hash && cached_width_satisfies(target, min_width)
            })
    }
}

impl MermaidCache {
    pub(super) fn new() -> Self {
        let cache_dir = jcode_env::cache_dir()
            .unwrap_or_else(std::env::temp_dir)
            .join("jcode")
            .join("mermaid");

        let _ = fs::create_dir_all(&cache_dir);

        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
            cache_dir,
            width_miss_floor: HashMap::new(),
        }
    }

    fn touch(&mut self, key: (u64, RenderProfile)) {
        if let Some(pos) = self.order.iter().position(|entry| *entry == key) {
            self.order.remove(pos);
        }
        self.order.push_back(key);
    }

    pub(super) fn get(
        &mut self,
        hash: u64,
        min_width: Option<u32>,
        profile: Option<RenderProfile>,
    ) -> Option<CachedDiagram> {
        if let Some(profile) = profile {
            return self.get_exact_profile(hash, min_width, profile);
        }

        if let Some((key, existing)) = self.order.iter().rev().find_map(|key| {
            let (entry_hash, _) = *key;
            let existing = self.entries.get(key)?;
            if entry_hash == hash && existing.matches_width(hash, min_width) {
                Some((*key, existing.clone()))
            } else {
                None
            }
        }) {
            if existing.path.exists() {
                super::record_cache_stat_syscall();
                self.touch(key);
                return Some(existing);
            }
            super::record_cache_stat_syscall();
            self.entries.remove(&key);
            if let Some(pos) = self.order.iter().position(|entry| *entry == key) {
                self.order.remove(pos);
            }
        }

        if let Some(found) = self.discover_on_disk(hash, min_width, None) {
            self.insert(hash, RenderProfile::default(), found.clone());
            return Some(found);
        }

        None
    }

    fn get_exact_profile(
        &mut self,
        hash: u64,
        min_width: Option<u32>,
        profile: RenderProfile,
    ) -> Option<CachedDiagram> {
        let key = (hash, profile);
        if let Some(existing) = self.entries.get(&key).cloned() {
            super::record_cache_stat_syscall();
            if existing.path.exists() && existing.matches_width(hash, min_width) {
                self.touch(key);
                return Some(existing);
            }
            self.entries.remove(&key);
            if let Some(pos) = self.order.iter().position(|entry| *entry == key) {
                self.order.remove(pos);
            }
        }

        if let Some(found) = self.discover_on_disk(hash, min_width, Some(profile)) {
            self.insert(hash, profile, found.clone());
            return Some(found);
        }

        None
    }

    /// In-memory-only lookup for `(hash, profile)`: returns a clone of the
    /// cached entry if present, without any `path.exists()` stat or on-disk
    /// discovery. Marks the entry as recently used so the hot scroll path keeps
    /// the working set warm in the LRU.
    fn get_in_memory(&mut self, hash: u64, profile: RenderProfile) -> Option<CachedDiagram> {
        let key = (hash, profile);
        let existing = self.entries.get(&key).cloned()?;
        self.touch(key);
        Some(existing)
    }

    /// In-memory-only lookup for `hash` under ANY render profile (most
    /// recently used wins). Still no filesystem access. Needed by the inline
    /// draw path: a transcript mermaid render lands under an aspect-tagged
    /// profile, while the draw thread runs outside that aspect scope, so an
    /// exact-profile lookup would never find it.
    fn get_in_memory_any_profile(&mut self, hash: u64) -> Option<CachedDiagram> {
        self.get_in_memory_any_profile_for_width(hash, None)
    }

    fn get_in_memory_any_profile_for_width(
        &mut self,
        hash: u64,
        min_width: Option<u32>,
    ) -> Option<CachedDiagram> {
        let key = self
            .order
            .iter()
            .rev()
            .find(|key| {
                key.0 == hash
                    && self
                        .entries
                        .get(key)
                        .is_some_and(|entry| entry.matches_width(hash, min_width))
            })
            .copied()?;
        let existing = self.entries.get(&key).cloned()?;
        self.touch(key);
        Some(existing)
    }

    fn get_preferred_width_or_any_in_memory(
        &mut self,
        hash: u64,
        min_width: Option<u32>,
    ) -> Option<CachedDiagram> {
        if let Some(existing) = self.get_in_memory_any_profile_for_width(hash, min_width) {
            return Some(existing);
        }
        let Some(min_width) = min_width.filter(|width| *width > 0) else {
            return self.get_in_memory_any_profile(hash);
        };

        let already_missed = self
            .width_miss_floor
            .get(&hash)
            .is_some_and(|missed_width| *missed_width >= min_width);
        if !already_missed {
            if let Some(found) = self.discover_on_disk(hash, Some(min_width), None) {
                let profile = parse_cache_filename(&found.path)
                    .map(|(_, _, profile)| profile)
                    .unwrap_or_default();
                self.insert(hash, profile, found.clone());
                return Some(found);
            }
            if self.width_miss_floor.len() >= RENDER_CACHE_MAX
                && !self.width_miss_floor.contains_key(&hash)
            {
                self.width_miss_floor.clear();
            }
            self.width_miss_floor
                .entry(hash)
                .and_modify(|width| *width = (*width).max(min_width))
                .or_insert(min_width);
        }

        self.get_in_memory_any_profile(hash)
    }

    pub(super) fn insert(&mut self, hash: u64, profile: RenderProfile, diagram: CachedDiagram) {
        self.width_miss_floor.remove(&hash);
        let key = (hash, profile);
        if let std::collections::hash_map::Entry::Occupied(mut entry) = self.entries.entry(key) {
            entry.insert(diagram);
            self.touch(key);
        } else {
            self.entries.insert(key, diagram);
            self.order.push_back(key);
            while self.order.len() > RENDER_CACHE_MAX {
                if let Some(old) = self.order.pop_front() {
                    self.entries.remove(&old);
                }
            }
        }
    }

    #[cfg(feature = "renderer")]
    pub(super) fn cache_path(
        &self,
        hash: u64,
        target_width: u32,
        profile: RenderProfile,
    ) -> PathBuf {
        // Include target width in filename for size-specific caching
        let suffix = profile.cache_suffix().unwrap_or_default();
        self.cache_dir
            .join(format!("{:016x}_w{}{}.png", hash, target_width, suffix))
    }

    pub(super) fn discover_on_disk(
        &self,
        hash: u64,
        min_width: Option<u32>,
        profile: Option<RenderProfile>,
    ) -> Option<CachedDiagram> {
        let mut candidates: Vec<(PathBuf, u32, RenderProfile)> = Vec::new();
        super::record_cache_stat_syscall();
        let entries = fs::read_dir(&self.cache_dir).ok()?;
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("png") {
                continue;
            }
            let Some((file_hash, width_hint, file_profile)) = parse_cache_filename(&path) else {
                continue;
            };
            if file_hash == hash && profile.is_none_or(|profile| profile == file_profile) {
                candidates.push((path, width_hint, file_profile));
            }
        }
        if candidates.is_empty() {
            return None;
        }

        let selected = if let Some(min_w) = min_width {
            candidates
                .iter()
                .filter(|(_, w, _)| cached_width_satisfies(*w, Some(min_w)))
                .min_by_key(|(_, w, _)| *w)
                .cloned()?
        } else {
            candidates
                .iter()
                .max_by_key(|(_, w, _)| *w)
                .cloned()
                .unwrap_or_else(|| candidates[0].clone())
        };

        let (path, width_hint, _) = selected;
        let (width, height) = get_png_dimensions(&path).unwrap_or((width_hint, width_hint));
        Some(CachedDiagram {
            path,
            width,
            height,
        })
    }
}

pub(super) fn cached_width_satisfies(width: u32, min_width: Option<u32>) -> bool {
    let Some(min_width) = min_width else {
        return true;
    };
    if min_width == 0 {
        return true;
    }
    width.saturating_mul(100) >= min_width.saturating_mul(CACHE_WIDTH_MATCH_PERCENT)
}

pub(super) fn parse_cache_filename(path: &Path) -> Option<(u64, u32, RenderProfile)> {
    let stem = path.file_stem()?.to_str()?;
    let (hash_hex, width_part) = stem.split_once("_w")?;
    let hash = u64::from_str_radix(hash_hex, 16).ok()?;
    let (width_text, profile) = if let Some((width, aspect)) = width_part.split_once("_a") {
        let aspect = aspect.parse::<u16>().ok()?;
        (
            width,
            RenderProfile {
                preferred_aspect_per_mille: Some(aspect),
            },
        )
    } else {
        (width_part, RenderProfile::default())
    };
    let width = width_text.parse::<u32>().ok()?;
    Some((hash, width, profile))
}

/// Source-keyed LRU of the complete, size-independent Form output. With only
/// 32 entries a single queue suffices for both lookup and eviction.
#[cfg(feature = "renderer")]
#[derive(Default)]
pub(super) struct LayoutCache {
    pub(super) entries: VecDeque<(u64, Arc<str>)>,
}

#[cfg(feature = "renderer")]
impl LayoutCache {
    pub(super) fn get(&mut self, hash: u64) -> Option<Arc<str>> {
        let index = self.entries.iter().position(|(key, _)| *key == hash)?;
        let entry = self.entries.remove(index)?;
        let svg = Arc::clone(&entry.1);
        self.entries.push_back(entry);
        Some(svg)
    }

    pub(super) fn insert(&mut self, hash: u64, svg: Arc<str>) {
        self.entries.retain(|(key, _)| *key != hash);
        self.entries.push_back((hash, svg));
        if self.entries.len() > LAYOUT_CACHE_MAX {
            self.entries.pop_front();
        }
    }
}

#[cfg(feature = "renderer")]
static LAYOUT_CACHE: LazyLock<Mutex<LayoutCache>> =
    LazyLock::new(|| Mutex::new(LayoutCache::default()));

#[cfg(feature = "renderer")]
fn form_svg(hash: u64, source: &str) -> anyhow::Result<(Arc<str>, f32)> {
    let cached = LAYOUT_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(hash);
    if let Ok(mut state) = MERMAID_DEBUG.lock() {
        if cached.is_some() {
            state.stats.layout_cache_hits += 1;
        } else {
            state.stats.layout_cache_misses += 1;
        }
    }
    if let Some(svg) = cached {
        return Ok((svg, 0.0));
    }

    let start = Instant::now();
    let bytes = form_mermaid::render(source).ok_or_else(|| {
        anyhow::anyhow!(
            "Form couldn't render this diagram. Use a supported ASCII flowchart or graph."
        )
    })?;
    let svg: Arc<str> = std::str::from_utf8(&bytes)?.into();
    let layout_ms = start.elapsed().as_secs_f32() * 1000.0;
    #[cfg(test)]
    record_layout_computation_for_test(hash);
    LAYOUT_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(hash, Arc::clone(&svg));
    Ok((svg, layout_ms))
}

pub(super) fn clear_layout_cache() {
    #[cfg(feature = "renderer")]
    LAYOUT_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entries
        .clear();
}

/// Entry count and exact payload bytes, excluding the small LRU bookkeeping.
pub(super) fn layout_cache_usage() -> (usize, u64) {
    #[cfg(feature = "renderer")]
    {
        let cache = LAYOUT_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        let bytes = cache.entries.iter().map(|(_, svg)| svg.len() as u64).sum();
        (cache.entries.len(), bytes)
    }
    #[cfg(not(feature = "renderer"))]
    {
        (0, 0)
    }
}

/// Test-only per-content layout computation counter. Unlike the global
/// hit/miss stats this is keyed by content hash, so parallel tests with
/// unique fixtures can assert exact layout counts without cross-test races.
#[cfg(test)]
pub(super) static LAYOUT_COMPUTATIONS: LazyLock<Mutex<HashMap<u64, u64>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

#[cfg(all(test, feature = "renderer"))]
fn record_layout_computation_for_test(hash: u64) {
    if let Ok(mut counts) = LAYOUT_COMPUTATIONS.lock() {
        *counts.entry(hash).or_insert(0) += 1;
    }
}

#[cfg(test)]
pub(super) fn layout_computations_for_test(hash: u64) -> u64 {
    LAYOUT_COMPUTATIONS
        .lock()
        .map(|counts| counts.get(&hash).copied().unwrap_or(0))
        .unwrap_or(0)
}

/// Drop all PNG render-cache entries (memory and on-disk files, every width
/// bucket and profile) for `content`, forcing the next render to rasterize
/// fresh. The width-aware cache lookup deliberately accepts wider cached PNGs
/// (`cached_width_satisfies`), which is right for resize reuse but wrong for
/// probes/tests that need deterministic geometry for a specific pane width.
pub fn evict_render_cache_for_content(content: &str) {
    evict_render_cache_by_hash(hash_content(content));
}

/// Test-only alias kept for the layout-tier cache tests: drop all PNG
/// render-cache entries for `hash` while the layout tier stays warm.
/// Simulates the bucket-crossing-resize / disk-eviction path.
#[cfg(test)]
pub(super) fn evict_render_cache_for_test(hash: u64) {
    evict_render_cache_by_hash(hash);
}

/// Test-only: insert a render-cache entry under the CURRENT render profile
/// (so a test can simulate a transcript render inside an aspect scope).
#[cfg(test)]
pub(super) fn insert_render_cache_entry_for_test(
    hash: u64,
    path: PathBuf,
    width: u32,
    height: u32,
) {
    if let Ok(mut cache) = RENDER_CACHE.lock() {
        cache.insert(
            hash,
            current_render_profile(),
            CachedDiagram {
                path,
                width,
                height,
            },
        );
    }
}

/// Test-only view of the hot-path in-memory lookup.
#[cfg(test)]
pub(super) fn get_cached_diagram_in_memory_for_test(hash: u64) -> Option<CachedDiagram> {
    get_cached_diagram_in_memory(hash)
}

fn evict_render_cache_by_hash(hash: u64) {
    let mut cache = RENDER_CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let keys: Vec<(u64, RenderProfile)> = cache
        .entries
        .keys()
        .filter(|(entry_hash, _)| *entry_hash == hash)
        .copied()
        .collect();
    for key in keys {
        if let Some(entry) = cache.entries.remove(&key) {
            let _ = fs::remove_file(&entry.path);
        }
        if let Some(pos) = cache.order.iter().position(|entry| *entry == key) {
            cache.order.remove(pos);
        }
    }
    // Also delete on-disk files not resident in memory: `discover_on_disk`
    // would otherwise resurrect them on the next lookup.
    if let Ok(entries) = fs::read_dir(&cache.cache_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if let Some((file_hash, _, _)) = parse_cache_filename(&path)
                && file_hash == hash
            {
                let _ = fs::remove_file(&path);
            }
        }
    }
}

pub(super) fn get_cached_diagram(hash: u64, min_width: Option<u32>) -> Option<CachedDiagram> {
    let profile = current_render_profile();
    let mut cache = RENDER_CACHE.lock().ok()?;
    if let Some(diagram) = cache.get(hash, min_width, Some(profile)) {
        return Some(diagram);
    }
    cache.get(hash, min_width, None)
}

/// In-memory-only render-cache lookup: returns the cached entry for `hash`
/// without touching the filesystem (no `path.exists()` stat, no `read_dir`
/// discovery). This is the hot-path lookup used by the inline-image scroll
/// renderer, which calls it for every visible and prefetched image *per frame*;
/// a per-frame stat syscall there shows up as tail-latency jank while scrolling
/// a transcript full of screenshots.
///
/// Correctness: a genuinely missing file degrades gracefully at the actual
/// decode point (`load_source_image`/`image::open` returns `None`, and the
/// stable-fit renderer falls back), so re-validating existence on every frame
/// buys nothing for the common case where the file is present.
pub(super) fn get_cached_diagram_in_memory(hash: u64) -> Option<CachedDiagram> {
    let profile = current_render_profile();
    let mut cache = RENDER_CACHE.lock().ok()?;
    cache
        .get_in_memory(hash, profile)
        .or_else(|| cache.get_in_memory(hash, RenderProfile::default()))
        // Transcript mermaid diagrams are rendered under an aspect-tagged
        // profile, but the draw path calls this outside that aspect scope.
        // Any cached PNG for the hash beats a permanently blank placeholder.
        .or_else(|| cache.get_in_memory_any_profile(hash))
}

pub(super) fn get_cached_diagram_prefer_width(
    hash: u64,
    min_width: Option<u32>,
) -> Option<CachedDiagram> {
    RENDER_CACHE
        .lock()
        .ok()?
        .get_preferred_width_or_any_in_memory(hash, min_width)
}

fn get_cached_diagram_for_profile(
    hash: u64,
    min_width: Option<u32>,
    profile: RenderProfile,
) -> Option<CachedDiagram> {
    let mut cache = RENDER_CACHE.lock().ok()?;
    cache.get(hash, min_width, Some(profile))
}

pub fn get_cached_path(hash: u64) -> Option<PathBuf> {
    get_cached_diagram(hash, None).map(|c| c.path)
}

#[cfg(feature = "renderer")]
fn invalidate_cached_image(hash: u64) {
    if let Ok(mut state) = IMAGE_STATE.lock() {
        state.remove(&hash);
    }
    if let Ok(mut kitty) = KITTY_VIEWPORT_STATE.lock() {
        kitty.remove(&hash);
    }
    if let Ok(mut source) = SOURCE_CACHE.lock() {
        source.remove(hash);
    }
    if let Ok(mut fitted) = FITTED_SOURCE_CACHE.lock() {
        fitted.remove_hash(hash);
    }
}

/// Result of attempting to render a mermaid diagram
pub enum RenderResult {
    /// Successfully rendered to image - includes content hash for state lookup
    Image {
        hash: u64,
        path: PathBuf,
        width: u32,
        height: u32,
    },
    /// Error during rendering
    Error(String),
}

/// Check if a code block language is mermaid
pub fn is_mermaid_lang(lang: &str) -> bool {
    let lang_lower = lang.to_lowercase();
    let is_mermaid = lang_lower == "mermaid" || lang_lower.starts_with("mermaid");
    if is_mermaid {
        // First sighting of mermaid content anywhere (streaming markdown,
        // transcript render, pinned pane) kicks off the system font-DB load in
        // the background so the eventual PNG render finds it warm. Doing this
        // here instead of at startup keeps diagram-free sessions from paying
        // the font scan at all. OnceLock-guarded: only the first call spawns.
        super::runtime::prewarm_svg_font_db_async();
    }
    is_mermaid
}

/// Check the worker's input bound before copying source into a cache or
/// a deferred task. The estimate is only a sizing hint: repeated references
/// need not add nodes. Form enforces the actual memory and work limits.
fn diagram_size(content: &str) -> Result<(usize, usize), String> {
    #[cfg(feature = "renderer")]
    if content.len() > form_mermaid::MAX_INPUT {
        return Err(format!(
            "Diagram exceeds Form's {} byte limit",
            form_mermaid::MAX_INPUT
        ));
    }
    Ok(svg::estimate_diagram_size(content))
}

/// Calculate optimal PNG dimensions based on terminal and diagram complexity
pub(super) fn calculate_render_size(
    node_count: usize,
    edge_count: usize,
    terminal_width: Option<u16>,
) -> (f64, f64) {
    let (width, height) = svg::calculate_render_size(node_count, edge_count, terminal_width);
    if let Some(aspect) = current_render_profile().preferred_aspect_ratio() {
        let profile_height = (width / aspect as f64).clamp(300.0, DEFAULT_RENDER_HEIGHT as f64);
        (width, profile_height)
    } else {
        (width, height)
    }
}

/// Render a mermaid code block to PNG (cached)
/// Now accepts optional terminal_width for adaptive sizing
pub fn render_mermaid(content: &str) -> RenderResult {
    render_mermaid_sized(content, None)
}

/// Render with explicit terminal width for adaptive sizing
pub fn render_mermaid_sized(content: &str, terminal_width: Option<u16>) -> RenderResult {
    render_mermaid_sized_internal(content, terminal_width, true)
}

/// Render without registering the diagram in ACTIVE_DIAGRAMS.
/// Useful for internal widget visuals that should not appear in the
/// user-visible diagram pane.
pub fn render_mermaid_untracked(content: &str, terminal_width: Option<u16>) -> RenderResult {
    render_mermaid_sized_internal(content, terminal_width, false)
}

pub(super) fn bump_deferred_render_epoch() {
    DEFERRED_RENDER_EPOCH.fetch_add(1, Ordering::Relaxed);
    if let Ok(mut state) = MERMAID_DEBUG.lock() {
        state.stats.deferred_epoch_bumps += 1;
    }
}

pub fn deferred_render_epoch() -> u64 {
    DEFERRED_RENDER_EPOCH.load(Ordering::Relaxed)
}

/// Test-only: advance the deferred-render epoch as if a background render
/// just completed, so cache layers that stamp pending placeholders can be
/// exercised deterministically without racing the real worker thread.
pub fn debug_bump_deferred_render_epoch_for_tests() {
    bump_deferred_render_epoch();
}

/// Announce that some other deferred renderer (e.g. the LaTeX image worker)
/// finished, so the shared epoch advances and UI caches holding placeholder
/// content rebuild on the next frame.
pub fn notify_deferred_render_completed() {
    bump_deferred_render_epoch();
    crate::notify_render_completed();
}

fn deferred_render_sender() -> &'static mpsc::Sender<DeferredRenderTask> {
    DEFERRED_RENDER_TX.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<DeferredRenderTask>();
        if let Err(err) = std::thread::Builder::new()
            .name("jcode-mermaid-deferred".to_string())
            .spawn(move || deferred_render_worker(rx))
        {
            crate::log_warn(&format!(
                "Failed to spawn mermaid deferred worker, falling back to synchronous rendering: {}",
                err
            ));
        }
        tx
    })
}

#[cfg(test)]
mod deferred_batch_tests {
    use super::*;

    #[test]
    fn deferred_worker_batches_mixed_tasks_and_skips_empty_batches() {
        for (tasks, expected_wakes) in [
            (vec![], 0),
            (vec![false; 65], 0),
            (vec![false, true, false, true], 1),
            (vec![true; 65], 3),
        ] {
            let (tx, rx) = mpsc::channel();
            let expected_count = tasks.len();
            for rendered in tasks {
                tx.send(rendered).unwrap();
            }
            drop(tx);
            let mut processed = 0;
            let mut wakes = 0;
            deferred_render_worker_with(
                rx,
                |rendered| {
                    processed += 1;
                    rendered
                },
                || wakes += 1,
            );
            assert_eq!(processed, expected_count);
            assert_eq!(wakes, expected_wakes);
        }
    }

    #[test]
    fn abandoned_mermaid_task_does_not_notify() {
        let (tx, rx) = mpsc::channel();
        tx.send(DeferredRenderTask {
            content: "abandoned-latex-toggle-regression".into(),
            terminal_width: Some(80),
            render_key: (u64::MAX - 1908, 80, RenderProfile::default()),
        })
        .unwrap();
        drop(tx);
        let mut wakes = 0;
        deferred_render_worker_with(rx, render_deferred_task, || wakes += 1);
        assert_eq!(
            wakes, 0,
            "skipped tasks must not bump the epoch or wake the UI"
        );
    }
}

fn deferred_render_worker(rx: mpsc::Receiver<DeferredRenderTask>) {
    deferred_render_worker_with(rx, render_deferred_task, || {
        bump_deferred_render_epoch();
        crate::notify_render_completed();
    });
}

fn deferred_render_worker_with<T>(
    rx: mpsc::Receiver<T>,
    mut render: impl FnMut(T) -> bool,
    mut notify: impl FnMut(),
) {
    loop {
        let Ok(task) = rx.recv() else {
            return;
        };
        let mut rendered_any = render(task);
        // Drain tasks queued while this one rendered before bumping the epoch:
        // each bump invalidates prepared-body caches, so a burst of diagrams
        // must not force one full transcript rebuild per diagram.
        // Keep a replenished queue from postponing UI wakeups indefinitely.
        for next in rx.try_iter().take(31) {
            rendered_any |= render(next);
        }
        // Skip tasks (pending request already gone) never changed render
        // output, so an all-skipped batch must not invalidate anything.
        if rendered_any {
            notify();
        }
    }
}

/// Render one deferred task. Returns false when the task was skipped because
/// its pending request is gone (stale geometry the UI already abandoned);
/// a skipped task must not count as a completed render for wakeup purposes.
fn render_deferred_task(task: DeferredRenderTask) -> bool {
    let register_active = match PENDING_RENDER_REQUESTS.lock() {
        Ok(pending) => pending
            .get(&task.render_key)
            .map(|request| request.register_active),
        Err(poisoned) => poisoned
            .into_inner()
            .get(&task.render_key)
            .map(|request| request.register_active),
    };

    let Some(register_active) = register_active else {
        if let Ok(mut state) = MERMAID_DEBUG.lock() {
            state.stats.deferred_worker_skips += 1;
        }
        return false;
    };

    if let Ok(mut state) = MERMAID_DEBUG.lock() {
        state.stats.deferred_worker_renders += 1;
    }

    let profile = task.render_key.2;
    let _ = with_preferred_aspect_ratio(profile.preferred_aspect_ratio(), || {
        render_mermaid_sized_internal(&task.content, task.terminal_width, register_active)
    });

    if let Ok(mut pending) = PENDING_RENDER_REQUESTS.lock() {
        pending.remove(&task.render_key);
    }
    true
}

pub(crate) fn is_likely_stream_update(previous: &str, next: &str) -> bool {
    let previous = previous.trim_end();
    let next = next.trim_end();
    if previous == next || previous.len().min(next.len()) < 16 {
        return false;
    }
    next.starts_with(previous) || previous.starts_with(next)
}

/// Streaming-friendly Mermaid rendering.
///
/// If the diagram is already cached, returns it immediately. Otherwise this
/// queues the heavy render work onto a background thread and returns `None`
/// so the caller can keep the UI responsive with a lightweight placeholder.
pub fn render_mermaid_deferred(content: &str, terminal_width: Option<u16>) -> Option<RenderResult> {
    render_mermaid_deferred_with_registration(content, terminal_width, false)
}

pub fn render_mermaid_deferred_with_registration(
    content: &str,
    terminal_width: Option<u16>,
    register_active: bool,
) -> Option<RenderResult> {
    render_mermaid_deferred_inner(content, terminal_width, register_active, None)
}

pub fn render_mermaid_deferred_with_stream_scope(
    content: &str,
    terminal_width: Option<u16>,
    stream_scope: u64,
) -> Option<RenderResult> {
    render_mermaid_deferred_inner(content, terminal_width, false, Some(stream_scope))
}

fn render_mermaid_deferred_inner(
    content: &str,
    terminal_width: Option<u16>,
    register_active: bool,
    stream_scope: Option<u64>,
) -> Option<RenderResult> {
    let (node_count, edge_count) = match diagram_size(content) {
        Ok(size) => size,
        Err(error) => return Some(RenderResult::Error(error)),
    };
    let hash = hash_content(content);
    crate::remember_mermaid_source(hash, content);

    let (target_width, _) = calculate_render_size(node_count, edge_count, terminal_width);
    let target_width_u32 = target_width as u32;
    let render_profile = current_render_profile();

    if let Some(cached) =
        get_cached_diagram_for_profile(hash, Some(target_width_u32), render_profile)
    {
        if register_active {
            register_active_diagram(hash, cached.width, cached.height, None);
        }
        return Some(RenderResult::Image {
            hash,
            path: cached.path,
            width: cached.width,
            height: cached.height,
        });
    }

    if let Some(err) = RENDER_ERRORS
        .lock()
        .ok()
        .and_then(|errors| errors.get(&hash).cloned())
    {
        return Some(RenderResult::Error(err));
    }

    let render_key = (hash, target_width_u32, render_profile);
    let should_enqueue =
        match PENDING_RENDER_REQUESTS.lock() {
            Ok(mut pending) => {
                let mut superseded = 0u64;
                pending.retain(|(_, pending_width, pending_profile), request| {
                    let same_stream_scope =
                        request.stream_scope.is_some() && request.stream_scope == stream_scope;
                    let same_profile = *pending_profile == render_profile;
                    let same_terminal_width = request.terminal_width == terminal_width;
                    let compatible_width =
                        cached_width_satisfies(*pending_width, Some(target_width_u32))
                            || cached_width_satisfies(target_width_u32, Some(*pending_width));
                    let supersede = same_stream_scope
                        && same_profile
                        && same_terminal_width
                        && compatible_width
                        && is_likely_stream_update(&request.content, content);
                    if supersede {
                        superseded = superseded.saturating_add(1);
                    }
                    !supersede
                });
                if superseded > 0
                    && let Ok(mut state) = MERMAID_DEBUG.lock()
                {
                    state.stats.deferred_superseded =
                        state.stats.deferred_superseded.saturating_add(superseded);
                }

                if let Some((_, existing_request)) = pending.iter_mut().find(
                    |((pending_hash, pending_width, pending_profile), _)| {
                        *pending_hash == hash
                            && *pending_profile == render_profile
                            && cached_width_satisfies(*pending_width, Some(target_width_u32))
                    },
                ) {
                    if register_active {
                        existing_request.register_active = true;
                    }
                    if let Ok(mut state) = MERMAID_DEBUG.lock() {
                        state.stats.deferred_deduped += 1;
                    }
                    false
                } else {
                    match pending.entry(render_key) {
                        Entry::Occupied(mut occupied) => {
                            if register_active {
                                occupied.get_mut().register_active = true;
                            }
                            if let Ok(mut state) = MERMAID_DEBUG.lock() {
                                state.stats.deferred_deduped += 1;
                            }
                            false
                        }
                        Entry::Vacant(vacant) => {
                            vacant.insert(PendingDeferredRender {
                                register_active,
                                terminal_width,
                                content: content.to_string(),
                                stream_scope,
                            });
                            if let Ok(mut state) = MERMAID_DEBUG.lock() {
                                state.stats.deferred_enqueued += 1;
                            }
                            true
                        }
                    }
                }
            }
            Err(_) => {
                return Some(render_mermaid_sized_internal(
                    content,
                    terminal_width,
                    register_active,
                ));
            }
        };

    if should_enqueue {
        let task = DeferredRenderTask {
            content: content.to_string(),
            terminal_width,
            render_key,
        };
        if deferred_render_sender().send(task).is_err() {
            if let Ok(mut pending) = PENDING_RENDER_REQUESTS.lock() {
                pending.remove(&render_key);
            }
            return Some(render_mermaid_sized_internal(
                content,
                terminal_width,
                register_active,
            ));
        }
    }

    None
}

fn render_mermaid_sized_internal(
    content: &str,
    terminal_width: Option<u16>,
    register_active: bool,
) -> RenderResult {
    if let Ok(mut state) = MERMAID_DEBUG.lock() {
        state.stats.total_requests += 1;
        state.stats.last_content_len = Some(content.len());
        state.stats.last_error = None;
        state.stats.last_parse_ms = None;
        state.stats.last_layout_ms = None;
        state.stats.last_svg_ms = None;
        state.stats.last_png_ms = None;
    }

    let (node_count, edge_count) = match diagram_size(content) {
        Ok(size) => size,
        Err(error) => {
            if let Ok(mut state) = MERMAID_DEBUG.lock() {
                state.stats.render_errors += 1;
                state.stats.last_error = Some(error.clone());
            }
            return RenderResult::Error(error);
        }
    };
    let light = terminal_is_light();
    let hash = hash_for_theme(content, light);
    crate::remember_mermaid_source(hash, content);
    let render_profile = current_render_profile();

    if let Ok(mut state) = MERMAID_DEBUG.lock() {
        state.stats.last_nodes = Some(node_count);
        state.stats.last_edges = Some(edge_count);
    }

    // Calculate target size
    let (target_width, target_height) =
        calculate_render_size(node_count, edge_count, terminal_width);
    let target_width_u32 = target_width as u32;
    let target_height_u32 = target_height as u32;

    if let Ok(mut state) = MERMAID_DEBUG.lock() {
        state.stats.last_target_width = Some(target_width_u32);
        state.stats.last_target_height = Some(target_height_u32);
    }

    // Check cache (memory + on-disk fallback, width-aware).
    if let Some(cached) =
        get_cached_diagram_for_profile(hash, Some(target_width_u32), render_profile)
    {
        if let Ok(mut state) = MERMAID_DEBUG.lock() {
            state.stats.cache_hits += 1;
            state.stats.last_hash = Some(format!("{:016x}", hash));
        }
        if register_active {
            // Register as active diagram (for pinned widget display)
            register_active_diagram(hash, cached.width, cached.height, None);
        }
        return RenderResult::Image {
            hash,
            path: cached.path,
            width: cached.width,
            height: cached.height,
        };
    }

    if let Ok(mut state) = MERMAID_DEBUG.lock() {
        state.stats.cache_misses += 1;
        state.stats.last_hash = Some(format!("{:016x}", hash));
    }

    #[cfg(not(feature = "renderer"))]
    {
        let msg = "Mermaid rendering is disabled in this build".to_string();
        if let Ok(mut errors) = RENDER_ERRORS.lock() {
            super::bounded_bookkeeping_insert(&mut errors, hash, msg.clone());
        }
        if let Ok(mut state) = MERMAID_DEBUG.lock() {
            state.stats.render_errors += 1;
            state.stats.last_error = Some(msg.clone());
        }
        RenderResult::Error(msg)
    }

    #[cfg(feature = "renderer")]
    {
        // Get cache path
        let png_path = {
            let cache = RENDER_CACHE
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            cache.cache_path(hash, target_width_u32, render_profile)
        };
        let _render_guard = RENDER_WORK_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        // Re-check cache after taking the render lock so a background worker that
        // just finished can satisfy this request without doing duplicate work.
        if let Some(cached) =
            get_cached_diagram_for_profile(hash, Some(target_width_u32), render_profile)
        {
            if let Ok(mut errors) = RENDER_ERRORS.lock() {
                errors.remove(&hash);
            }
            if let Ok(mut state) = MERMAID_DEBUG.lock() {
                state.stats.cache_hits += 1;
                state.stats.last_hash = Some(format!("{:016x}", hash));
            }
            if register_active {
                register_active_diagram(hash, cached.width, cached.height, None);
            }
            return RenderResult::Image {
                hash,
                path: cached.path,
                width: cached.width,
                height: cached.height,
            };
        }

        let render_start = Instant::now();
        let render_result = jcode_tui_style::catch_recoverable_panic(|| -> anyhow::Result<_> {
            let (svg, layout_ms) = form_svg(hash, content)?;
            if let Some(parent) = png_path.parent() {
                fs::create_dir_all(parent)?;
            }
            let mut stages = svg::write_form_png(
                &svg,
                &png_path,
                (target_width_u32, target_height_u32),
                light,
            )?;
            stages.layout_ms = layout_ms;
            Ok(stages)
        })
        .unwrap_or_else(|payload| {
            Err(anyhow::anyhow!(
                "Renderer panic: {}",
                panic_payload_to_string(payload.as_ref())
            ))
        });
        let render_ms = render_start.elapsed().as_secs_f32() * 1000.0;
        let stages = match render_result {
            Ok(stages) => stages,
            Err(error) => {
                let message = error.to_string();
                if let Ok(mut errors) = RENDER_ERRORS.lock() {
                    super::bounded_bookkeeping_insert(&mut errors, hash, message.clone());
                }
                if let Ok(mut state) = MERMAID_DEBUG.lock() {
                    state.stats.render_errors += 1;
                    state.stats.last_render_ms = Some(render_ms);
                    state.stats.last_error = Some(message.clone());
                }
                return RenderResult::Error(message);
            }
        };

        // These are the pixmap's actual dimensions, not the requested box.
        let (width, height) = (stages.measured_width, stages.measured_height);
        if let Ok(mut errors) = RENDER_ERRORS.lock() {
            errors.remove(&hash);
        }
        if let Ok(mut state) = MERMAID_DEBUG.lock() {
            state.stats.render_success += 1;
            state.stats.last_render_ms = Some(render_ms);
            state.stats.last_layout_ms = Some(stages.layout_ms);
            state.stats.last_svg_ms = Some(stages.svg_ms);
            state.stats.last_png_ms = Some(stages.png_ms);
            state.stats.last_measured_width = Some(width);
            state.stats.last_measured_height = Some(height);
            state.stats.last_viewbox_width = Some(stages.viewbox_width);
            state.stats.last_viewbox_height = Some(stages.viewbox_height);
            state.stats.last_png_width = Some(width);
            state.stats.last_png_height = Some(height);
        }

        // Cache the result
        {
            let mut cache = RENDER_CACHE
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            cache.insert(
                hash,
                render_profile,
                CachedDiagram {
                    path: png_path.clone(),
                    width,
                    height,
                },
            );
        }
        // If we re-rendered at a new size/path, force widget state to reload.
        invalidate_cached_image(hash);

        if register_active {
            // Register this diagram as active for info widget display
            register_active_diagram(hash, width, height, None);
        }

        RenderResult::Image {
            hash,
            path: png_path,
            width,
            height,
        }
    }
}

#[cfg(test)]
mod font_prewarm_tests {
    /// The lazy prewarm must fire exactly on first mermaid detection, so a
    /// diagram-free session never loads the font DB and a diagram session
    /// warms it before the render path needs it.
    #[test]
    fn mermaid_detection_triggers_font_db_prewarm() {
        assert!(!super::is_mermaid_lang("rust"), "sanity: non-mermaid");
        // No spawn yet for non-mermaid langs (flag may already be set if
        // another test rendered a diagram first, so only assert the positive
        // path below).
        assert!(super::is_mermaid_lang("mermaid"));
        assert!(
            crate::SVG_FONT_DB_PREWARM_STARTED.get().is_some(),
            "first mermaid sighting must kick off the font-DB prewarm"
        );
    }
}

#[cfg(test)]
mod width_selection_tests {
    use super::*;

    fn test_cache(name: &str) -> MermaidCache {
        let cache_dir = std::env::temp_dir().join(format!(
            "jcode-mermaid-width-{name}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&cache_dir);
        fs::create_dir_all(&cache_dir).expect("create cache fixture");
        MermaidCache {
            entries: HashMap::new(),
            order: VecDeque::new(),
            cache_dir,
            width_miss_floor: HashMap::new(),
        }
    }

    #[test]
    fn pane_expansion_prefers_wider_disk_rendition_then_memoizes_misses() {
        const HASH: u64 = 0xA11C_E55D_1A6A_0001;
        let mut cache = test_cache("prefer-wide");
        let narrow = CachedDiagram {
            path: cache.cache_dir.join(format!("{HASH:016x}_w100.png")),
            width: 100,
            height: 50,
        };
        cache.insert(
            HASH,
            RenderProfile {
                preferred_aspect_per_mille: Some(1000),
            },
            narrow,
        );
        let wide_path = cache.cache_dir.join(format!("{HASH:016x}_w220.png"));
        fs::write(&wide_path, []).expect("write wider cache fixture");

        let selected = cache
            .get_preferred_width_or_any_in_memory(HASH, Some(200))
            .expect("wider rendition");
        assert_eq!(selected.width, 220);

        fs::remove_file(&wide_path).expect("remove wider fixture");
        cache.entries.retain(|_, entry| entry.width == 100);
        cache.order.retain(|key| cache.entries.contains_key(key));
        let selected = cache
            .get_preferred_width_or_any_in_memory(HASH, Some(300))
            .expect("narrow fallback");
        assert_eq!(selected.width, 100);
        assert_eq!(cache.width_miss_floor.get(&HASH), Some(&300));
        let selected_again = cache
            .get_preferred_width_or_any_in_memory(HASH, Some(300))
            .expect("memoized narrow fallback");
        assert_eq!(selected_again.width, 100);
        assert_eq!(cache.width_miss_floor.get(&HASH), Some(&300));

        let _ = fs::remove_dir_all(&cache.cache_dir);
    }
}
