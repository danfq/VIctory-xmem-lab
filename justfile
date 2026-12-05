# helpers for the lab fork: run `just` to list them
# this file lives only on the fork: `just pr-branch` keeps it out of upstream pull requests

set shell := ["bash", "-euo", "pipefail", "-c"]

upstream := "origin"
upstream_repo := "lobomfz/VIctory-xmem"
fork := "lab"
fork_repo := "danfq/VIctory-xmem-lab"
jobs := env("JOBS", "6")
patched_proton := env("HOME") / ".local/share/victory-proton/proton-cachyos-slr-yieldpatch"
root := env("PLAY_ROOT", justfile_directory())
measure_window := env("MEASURE_WINDOW", "60")

# commits touching these are fork-only and never go into upstream pull requests
fork_only := "justfile tools/measure.py .github/workflows/build.yml xtask/src/policy.rs README.md"

[doc("List the recipes")]
default:
    @just --list --unsorted

# --- build ---

[doc("Fetch and build the dependencies and VIctory (optionally only some steps)")]
setup *steps:
    ./setup.sh {{ steps }}

[doc("Build victory.exe (release)")]
build:
    JOBS={{ jobs }} nice ./build.sh

[doc("Type-check the Windows build without linking")]
check:
    JOBS={{ jobs }} nice ./build.sh check

# --- game ---
# these run in `root`: the checkout with run.conf, local/ and a built victory.exe
# play from another one with PLAY_ROOT=<path> or `just root=<path> play`

[doc("Translate the game's shaders that are not in the cache yet")]
shaders:
    {{ root }}/run.sh shaders

[confirm("Delete all translated shaders (local/cache/shaders) and translate them again? This takes a while.")]
[doc("Delete the translated shaders and translate them all again")]
shaders-rebuild:
    rm -rf {{ root }}/local/cache/shaders
    {{ root }}/run.sh shaders

[doc("Prepare the pipelines used so far, so they do not stutter in game")]
warm:
    {{ root }}/run.sh warm

[doc("Play; settings go after, e.g. `just play VICTORY_YIELD=spin`; --measure records the run in local/measure")]
[positional-arguments]
play *args:
    #!/usr/bin/env bash
    set -euo pipefail
    measure=0
    settings=()
    for a in "$@"; do
        if [ "$a" = --measure ]; then measure=1; else settings+=("$a"); fi
    done
    if [ "$measure" = 1 ]; then
        # every present is logged so the measurer sees frame times, not only 5 s averages
        settings=(VICTORY_PRESENT_TIMING=1 "${settings[@]}")
        python3 -I -u "{{ justfile_directory() }}/tools/measure.py" "{{ root }}" --window {{ measure_window }} --since "$(date +%s)" &
        measurer=$!
        # run.sh returns when the game is closed: then the summary is written
        trap 'kill -TERM $measurer 2>/dev/null; wait $measurer' EXIT
    fi
    "{{ root }}/run.sh" play "${settings[@]}"

[doc("Play with the patched Wine copy (NtYieldExecution without the getrusage pair)")]
[positional-arguments]
play-patched-wine *args:
    PROTON={{ patched_proton }} {{ just_executable() }} --justfile {{ justfile() }} root={{ root }} play "$@"

[doc("Summarize a run's in-world frame rate (default: the latest run)")]
fps log="":
    {{ root }}/tools/session-fps.sh {{ log }}

[doc("Show the latest measured runs, newest first")]
measures count="5":
    #!/usr/bin/env bash
    set -euo pipefail
    shopt -s nullglob
    runs=("{{ root }}"/local/measure/*.txt)
    [ ${#runs[@]} -gt 0 ] || { echo "No measured runs yet: play with \`just play --measure\`."; exit 0; }
    ls -t "${runs[@]}" | head -n {{ count }} | while read -r f; do
        sed -n '1,/^$/p' "$f" | grep -E '^(run|wine)|VICTORY_(YIELD|FRAME|LATE|FSR)' || true
        grep -E '^(in world|whole run)' "$f" || echo "(still running, or nothing in world yet)"
        echo
    done

[doc("Follow the latest run log")]
log:
    tail -f {{ root }}/local/run/last.log

# --- git and releases ---

[doc("Merge the latest upstream main into the current branch")]
sync:
    git fetch {{ upstream }}
    git merge --no-edit {{ upstream }}/main

[doc("Push the current branch to the fork's main")]
push:
    git push {{ fork }} HEAD:main

[doc("Build on GitHub Actions without releasing")]
ci-build ref="main":
    gh workflow run build.yml -R {{ fork_repo }} --ref {{ ref }}
    @echo "Started. Follow it with: gh run watch -R {{ fork_repo }}"

[doc("Release the fork's main: bump the version (patch, minor or major); CI tags and publishes it")]
release bump="patch":
    #!/usr/bin/env bash
    set -euo pipefail
    case "{{ bump }}" in patch|minor|major) ;; *) echo "bump must be patch, minor or major" >&2; exit 1;; esac
    git fetch -q {{ fork }}
    # release exactly what is on the fork's main, and nothing unpushed
    if [ -n "$(git status --porcelain)" ]; then echo "The working tree has uncommitted changes." >&2; exit 1; fi
    head=$(git rev-parse HEAD); remote=$(git rev-parse {{ fork }}/main)
    if [ "$head" != "$remote" ]; then echo "HEAD is not the fork's main ({{ fork }}/main). Push or switch first (just push)." >&2; exit 1; fi
    latest=$(git ls-remote --tags --refs {{ fork }} 'v*' | sed 's#.*refs/tags/##' | grep -E '^v[0-9]+\.[0-9]+\.[0-9]+$' | sort -V | tail -1 || true)
    if [ -z "$latest" ]; then
        next=v0.1.0
    else
        IFS=. read -r major minor patch <<< "${latest#v}"
        case "{{ bump }}" in
            major) next="v$((major + 1)).0.0" ;;
            minor) next="v${major}.$((minor + 1)).0" ;;
            patch) next="v${major}.${minor}.$((patch + 1))" ;;
        esac
    fi
    echo "Latest release: ${latest:-none}"
    echo "Next release:   $next (main at ${head:0:7})"
    if [ "${DRY:-0}" = 1 ]; then echo "Dry run, nothing started."; exit 0; fi
    if [ "${YES:-0}" != 1 ]; then
        read -r -p "Publish $next as a pre-release? [y/N] " answer
        [ "$answer" = y ] || [ "$answer" = Y ] || { echo "Cancelled."; exit 1; }
    fi
    gh workflow run build.yml -R {{ fork_repo }} --ref main -f release=true -f tag="$next"
    echo "Started. Follow it with: gh run watch -R {{ fork_repo }}"

[doc("Start a pull-request branch from upstream main with the given commits, in its own worktree")]
pr-branch name +commits:
    #!/usr/bin/env bash
    set -euo pipefail
    git fetch -q {{ upstream }}
    if git rev-parse -q --verify "refs/heads/{{ name }}" > /dev/null; then echo "Branch {{ name }} already exists." >&2; exit 1; fi
    # refuse fork-only commits unless explicitly allowed
    for c in {{ commits }}; do
        for f in $(git diff-tree --no-commit-id --name-only -r "$c"); do
            for p in {{ fork_only }}; do
                if [ "$f" = "$p" ] && [ "${ALLOW_FORK_ONLY:-0}" != 1 ]; then
                    echo "Commit $(git log -1 --format='%h %s' "$c") touches $f, which is fork-only." >&2
                    echo "Leave it out, or set ALLOW_FORK_ONLY=1 if you really mean it." >&2
                    exit 1
                fi
            done
        done
    done
    # a sibling worktree, so the current checkout (maybe the one you play from) is never switched
    dir="$(dirname "$PWD")/VIctory-xmem-pr-$(echo "{{ name }}" | tr '/' '-')"
    git worktree add -q -b "{{ name }}" "$dir" "{{ upstream }}/main"
    git -C "$dir" cherry-pick {{ commits }}
    echo "Ready in $dir"
    echo "Push and open the PR with:"
    echo "  git -C $dir push {{ fork }} {{ name }}"
    echo "  gh pr create -R {{ upstream_repo }} --head danfq:{{ name }} --base main"
