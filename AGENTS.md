# Build versioning

- Increment the application version before every build. Never produce a build using the version from a previous build.

# Git

- Git write operations, including creating commits, are allowed in this repository.
- After completing a task, always push its commits to `origin/master` without waiting for a separate request. Fetch the latest `master` first and check for merge conflicts.
- If there are conflicts, stop before pushing and report the affected files. Never force-push to `master`. Verify the remote commit after each push.
