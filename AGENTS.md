# AGENTS.md

- Read "What belongs here" in the README before adding a crate or dependency.
- Run `just ci` before pushing.
- Never add AI attribution, assistant-session links or tool vanity lines to
  commit messages or pull request descriptions.
- Prefer early returns, private items and files under 1,000 lines.
- Saved jobs depend on what a trigger means. A change to a next-run time needs
  a new variant or a migration in every app, not an edit in place.
