# Copilot instructions

## Commit messages

- Always write commit messages in English, even if the code, comments or issues are in another language.
- Follow the Conventional Commits specification: `<type>(<optional scope>): <description>`.
- Allowed types: `feat`, `fix`, `docs`, `style`, `refactor`, `perf`, `test`, `build`, `ci`, `chore`, `revert`.
- Summary line: imperative mood ("add", not "added" or "adds"), lowercase after the colon, no trailing period, 72 characters max.
- Use a scope when the change is limited to one area (e.g. `feat(auth): add password reset`).
- Add a body only when the change needs explaining: leave a blank line after the summary, wrap at 72 characters, explain what changed and why, not how.
- Breaking changes: add `!` after the type or scope (e.g. `feat(api)!: ...`) and a `BREAKING CHANGE:` footer describing the impact.
- Reference issues in the footer when relevant (e.g. `Closes #42`).
- One logical change per commit; do not list every file touched.
