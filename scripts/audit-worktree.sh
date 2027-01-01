#!/usr/bin/env bash
# Copies this checkout's pending changes into a detached worktree for the
# `audit` agent. Prints `WT=<path>`, or `EMPTY_DIFF` when nothing is pending.
set -euo pipefail

src=$(git rev-parse --show-toplevel)
common=$(git -C "$src" rev-parse --path-format=absolute --git-common-dir)
# By git dir: a standalone clone and an app's submodule get their own.
id=$(printf %s "$common" | sha1sum | cut -c1-8)
wt="${XDG_DATA_HOME:-$HOME/.local/share}/opencode/worktrees/gst-aaudiosink-$id/audit"
head=$(git -C "$src" rev-parse HEAD)

if git -C "$src" diff --quiet HEAD \
  && [ -z "$(git -C "$src" ls-files --others --exclude-standard)" ]; then
  echo EMPTY_DIFF
  exit 0
fi

if [ -e "$wt/.git" ]; then
  # The reset and clean must only ever run in this repo's audit worktree.
  [ "$(git -C "$wt" rev-parse --path-format=absolute --git-common-dir)" = "$common" ] \
    || { echo "refusing: $wt belongs to another repository" >&2; exit 1; }
  git -C "$wt" reset --hard --quiet
  git -C "$wt" clean -fd --quiet
  git -C "$wt" checkout --detach --quiet "$head"
else
  mkdir -p "$(dirname "$wt")"
  git -C "$src" worktree prune
  git -C "$src" worktree add --quiet --detach "$wt" "$head"
fi

if ! git -C "$src" diff --quiet HEAD; then
  # Flags against the user's diff config (noprefix, external tools).
  git -C "$src" diff --no-ext-diff --no-textconv --no-color \
    --src-prefix=a/ --dst-prefix=b/ --binary HEAD | git -C "$wt" apply --index
fi
git -C "$src" ls-files --others --exclude-standard -z \
  | (cd "$src" && xargs -0 -r cp --parents -t "$wt" --)
# Ignored files the build needs.
for f in Cargo.lock local.properties; do
  if [ -f "$src/$f" ]; then cp "$src/$f" "$wt/"; fi
done
echo "WT=$wt"
