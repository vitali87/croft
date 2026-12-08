fix: Keep `net::AgentBuilder::timeout_read` as a per-read idle timeout under `ureq 3` so large streaming downloads (such as the CodeQL CLI archive) are not aborted while actively receiving data.
