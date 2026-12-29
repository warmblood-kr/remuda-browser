remuda.ls = function() return {
  { name = "plain", alive = true, attached = false },
  { name = "busy", alive = true, attached = true, program_status = { state = "working" }, program_status_fresh = true },
  { name = "resting", alive = true, attached = false, program_status = { state = "idle" }, program_status_fresh = true },
  { name = "waiting", alive = true, attached = false, program_status = { state = "blocked" }, program_status_fresh = true },
  { name = "stale", alive = true, attached = false, program_status = { state = "idle" }, program_status_fresh = false },
  { name = "agent", alive = true, attached = false },
  { name = "gone", alive = false, attached = false },
} end
remuda.session_detail = function(s)
  if s.name == "agent" or s.name == "gone" then return "claude · opus · 12K" end
end
