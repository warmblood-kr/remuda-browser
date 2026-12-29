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
task() { r butler task "$@"; }
ticket() { task browse | sed -n 's/.*"start_ticket":"\([[:alnum:]]*\)".*/\1/p'; }
run_for() { r -e "return remuda.butler.task_roles.db():query([[SELECT id FROM task_runs WHERE task=? AND role=? ORDER BY rowid DESC]],{'$1','$2'})[1].id"; }
member() {
 r -e "local a=remuda.butler.task_execution.verified('$1','$2','$3');local m=remuda.butler.task_space;return m.cli(remuda.cli.parse(m.spec,{$4}),{tag='member',id=a.member,instance_id=a.instance})"
}
key=$(ticket)
id=$(task begin "$key" codex 'Summer report')
writer=$(run_for "$id" assistant)
entry=$(r -e 'return remuda._butler_new_ulid()')
task record "$id" "$entry" 'Choose a color' >/dev/null
task invite "$id" "$entry" assistant "$writer" >/dev/null
member "$id" assistant "$writer" "'take','$id','$entry','$writer'" >/dev/null
member "$id" assistant "$writer" "'answer','$id','$entry','$writer','Blue meadow'" >/dev/null
decision=$(r -e 'return remuda._butler_new_ulid()')
task adopt "$id" "$decision" "$entry" "$writer" - 'Calendar confirmed' >/dev/null
task browse "$id" | grep -q 'Calendar confirmed'
snapshot() {
 r -e 'local db=remuda.butler.task_roles.db()
 local counts={}
 for _,name in ipairs({"task_runs","task_starts","simple_inbox","task_work_starts","task_questions","task_blockers","task_reviews","task_decisions"}) do
   counts[#counts+1]=db:query("SELECT count(*) AS n FROM "..name,{})[1].n
 end
 return table.concat(counts,",")'
}
before_reads=$(snapshot)
inspect() {
  [[ $(snapshot) == "$before_reads" ]]
  r -e "local db=remuda.butler.task_roles.db()
    local rows=db:query([[SELECT d.reason,r.answer FROM task_decisions d JOIN task_reviews r
      ON d.task=r.task AND d.entry=r.entry AND d.run=r.run
      WHERE d.task=? AND d.ticket=? AND d.run=? AND d.entry=?]],{'$id','$decision','$writer','$entry'})
    assert(#rows==1 and rows[1].reason=='Calendar confirmed' and rows[1].answer=='Blue meadow')
    assert(#remuda.ls()==$1)"
}
observe() {
  "$app" >"$T/window.log" 2>&1 &
  local pid=$! rc=0
  "$probe" "$pid" "$T/frame.png" || rc=$?
  kill "$pid" 2>/dev/null || true
  wait "$pid" || true
  return "$rc"
}
echo "Before: runs, starts, inbox, work starts, questions, blockers, reviews, decisions = $before_reads"
live=$(r -e "return #remuda.ls()")
observe
inspect "$live"
echo "Initial view unchanged, live=$live"
r stop -f
wait "$ISOLATED_DAEMON_PID" || true
r daemon >"$T/restart.log" 2>&1 &
ISOLATED_DAEMON_PID=$!
for _ in $(seq 70); do [[ -S "$REMUDA_RUNTIME_DIR/remuda/$S.sock" ]] && break; sleep 0.1; done
isolated_env_check_daemon
echo "Isolated daemon restarted; Browser first"
observe
inspect 0
echo "Same decision, answer and reason; after=$(snapshot); live=0"
