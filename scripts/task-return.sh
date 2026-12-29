#!/usr/bin/env bash
set -euo pipefail
trap 'echo "task flow failed at line $LINENO" >&2' ERR
REPO=$1
app=$2
probe=$3
REMUDA_BIN=${REMUDA_BIN:-remuda}
REMUDA_BIN=$(command -v "$REMUDA_BIN")
source "$REPO/tests/lib/isolated_env.sh"
isolated_env_prepare tsgui default
export XDG_STATE_HOME="$T/state" XDG_CACHE_HOME="$T/cache" TMPDIR="$T/tmp/"
mkdir -p "$XDG_STATE_HOME" "$XDG_CACHE_HOME" "$TMPDIR"
cd "$T"
export REMUDA_NO_UPDATE_CHECK=1
export REMUDA_BUTLER_OPERATOR_MAILBOX_ID=01ARZ3NDEKTSV4RRFFQ69G5FAV

mod="$XDG_DATA_HOME/remuda/mods/butler"
mkdir -p "$mod"
cp -R "$REPO/extension.toml" "$REPO/packages" "$mod/"
r() { "$REMUDA_BIN" -s "$S" "$@"; }
r daemon >"$T/daemon.log" 2>&1 &
ISOLATED_DAEMON_PID=$!
for _ in $(seq 70); do [[ -S "$REMUDA_RUNTIME_DIR/remuda/$S.sock" ]] && break; sleep 0.1; done
isolated_env_check_daemon
r cluster init --no-listen >/dev/null
r -e 'remuda._butler_argv={"/bin/sh","-c","sleep 450"};remuda._butler_skip_relay=true;remuda._butler_readiness_timeout=1;remuda.exec("butler");remuda._butler_agent_builders.codex=function() return {"/bin/sh","-c","sleep 450"} end' >/dev/null
cat > "$T/reply.lua" <<'LUA'
local db=remuda.butler.task_roles.db()
local rows=assert(db:query([[SELECT s.task,r.assignment,t.alias,t.id FROM task_starts s JOIN task_roles r ON s.task=r.task JOIN task_runs t ON t.task=r.task AND t.role=r.role WHERE r.role='assistant' AND s.request='Summer report']],{}))
assert(#rows==1)
local a=rows[1]
local agent=remuda.butler.task_execution.verified(a.task,'assistant',a.id)
assert(agent)
local m=assert(remuda._butler_reply(a.alias,a.assignment,'Blue meadow'):match('^queued (%S+)'))
remuda._synthetic={message=m,task=a.task,assignment=a.assignment,run=a.id}
assert(remuda._butler_operator_inbox.task_reply(a.assignment,m).text=="Blue meadow")
LUA
"$app" >"$T/window.log" 2>&1 &
pid=$!
rc=0
"$probe" "$pid" "$T/frame.png" "$REMUDA_BIN" "$T/reply.lua" || rc=$?
kill "$pid" 2>/dev/null || true
wait "$pid" || true
if [[ $rc != 0 ]]; then exit "$rc"; fi
r -e 'local db=remuda.butler.task_roles.db()
 local a=assert(remuda._synthetic)
 for _,name in ipairs({"task_starts","task_runs","task_decisions","task_sources"}) do
   assert(db:query("SELECT count(*) AS n FROM "..name,{})[1].n==1,name)
 end
 local row=assert(db:query([[SELECT d.reason,s.body FROM task_sources s
 JOIN task_decisions d ON d.task=s.task AND d.ticket=s.ticket
 JOIN task_runs t ON t.task=s.task JOIN task_roles r ON r.task=s.task AND r.role=t.role
 WHERE s.task=? AND s.assignment=? AND s.message=? AND r.assignment=s.assignment
 AND s.author=r.original AND t.id=?]],{a.task,a.assignment,a.message,a.run})[1])
 assert(row.reason=="Calendar confirmed" and row.body=="Blue meadow")
 assert(#remuda.ls()==2)'
echo "Verified one start, one run, one exact Inbox source and one matching decision. No extra sessions."
