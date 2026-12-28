/// The project a working directory belongs to: the repository of a worktree
/// under a `worktrees/<repo>/` directory, else its last component. Empty when
/// the path names none.
#[must_use]
pub fn project(cwd: &str) -> &str {
    let mut last = "";
    // The part after the last `worktrees`.
    let mut repo = None;
    for part in cwd.split(['/', '\\']).filter(|part| !part.is_empty()) {
        if last == "worktrees" {
            repo = Some(part);
        } else if part == "worktrees" {
            repo = None;
        }
        last = part;
    }
    repo.unwrap_or(last)
}
