//! Creating and deleting a file on the far host, for the tree in a remote
//! session, by the nvim running there. Each chunk answers once, on
//! `view_bridge`, with the generation it was asked under and whether it
//! succeeded, which view reads as it reads its own create and delete.

use rmpv::Value;

use crate::handle::{EngineError, EngineHandle};

/// The Lua both chunks open with: it reads the arguments and defines
/// `inside`, which holds when `path` names a place beneath `root`, an
/// absolute folder, through plain names alone.
macro_rules! prelude {
    () => {
        "\
local channel, generation, root, path = ...
local function inside()
  if root:sub(1, 1) ~= '/' then
    return false
  end
  local top = root:gsub('/+$', '') .. '/'
  if path:sub(1, #top) ~= top then
    return false
  end
  for part in vim.gsplit(path:sub(#top + 1), '/', { plain = true }) do
    if part == '' or part == '.' or part == '..' then
      return false
    end
  end
  return true
end
"
    };
}

/// Creates an empty file at `path` on the host nvim runs on, as view's own
/// create does on this one: a path that exists, a folder that does not, or
/// a path outside `root` is refused, and no folder is created.
///
/// Takes view's channel id, the generation, the root and the path, both
/// absolute. Answers with `far_create`, the generation and whether the file
/// was created.
pub const FAR_CREATE_CHUNK: &str = concat!(
    prelude!(),
    "\
local ok = false
if inside() then
  local fd = vim.uv.fs_open(path, 'wx', 438)
  if fd then
    vim.uv.fs_close(fd)
    ok = true
  end
end
vim.rpcnotify(channel, 'view_bridge', 'far_create', generation, ok)"
);

/// Deletes the file at `path` on the host nvim runs on, as view's own
/// delete does on this one: a folder, a path that does not exist, or a
/// path outside `root` is refused. A link is removed and what it points at
/// is left.
///
/// Takes view's channel id, the generation, the root and the path, both
/// absolute. Answers with `far_delete`, the generation and whether the file
/// was deleted.
pub const FAR_DELETE_CHUNK: &str = concat!(
    prelude!(),
    "\
local ok = false
if inside() then
  local stat = vim.uv.fs_lstat(path)
  if stat and stat.type ~= 'directory' then
    ok = vim.uv.fs_unlink(path) == true
  end
end
vim.rpcnotify(channel, 'view_bridge', 'far_delete', generation, ok)"
);

impl EngineHandle {
    /// Asks the nvim at the other end of this connection to create an
    /// empty file at `path` beneath `root` on its own host. The answer
    /// crosses back as `Msg::TreeCreateFileResult` tagged `generation`. A
    /// notify: nothing waits on nvim.
    ///
    /// # Errors
    ///
    /// Returns `EngineError::Closed` if the connection's writer thread has
    /// already exited.
    pub fn far_create_file(
        &self,
        generation: u64,
        root: &str,
        path: &str,
    ) -> Result<(), EngineError> {
        self.far_file_call(FAR_CREATE_CHUNK, generation, root, path)
    }

    /// Asks the nvim at the other end of this connection to delete the
    /// file at `path` beneath `root` on its own host. The answer crosses
    /// back as `Msg::TreeDeleteFileResult` tagged `generation`, on the
    /// terms of [`far_create_file`](Self::far_create_file).
    ///
    /// # Errors
    ///
    /// Returns `EngineError::Closed` if the connection's writer thread has
    /// already exited.
    pub fn far_delete_file(
        &self,
        generation: u64,
        root: &str,
        path: &str,
    ) -> Result<(), EngineError> {
        self.far_file_call(FAR_DELETE_CHUNK, generation, root, path)
    }

    fn far_file_call(
        &self,
        chunk: &str,
        generation: u64,
        root: &str,
        path: &str,
    ) -> Result<(), EngineError> {
        self.notify(
            "nvim_exec_lua",
            vec![
                Value::from(chunk),
                Value::Array(vec![
                    Value::from(self.channel_id),
                    Value::from(generation),
                    Value::from(root),
                    Value::from(path),
                ]),
            ],
        )
    }
}
