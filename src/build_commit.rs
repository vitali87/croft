//! The git commit this croft was built from.

/// Short git commit hash (with `-dirty` when the working tree has uncommitted
/// changes), kept behind a non-inlined boundary so clean-to-dirty provenance
/// transitions only recompile this tiny module instead of large UI callers.
#[inline(never)]
pub(crate) fn git_hash() -> &'static str {
    env!("CROFT_GIT_HASH")
}

/// Full git commit hash (with `-dirty` when the working tree has uncommitted
/// changes), kept behind a non-inlined boundary for incremental build stability.
#[inline(never)]
pub(crate) fn git_hash_full() -> &'static str {
    env!("CROFT_GIT_HASH_FULL")
}
