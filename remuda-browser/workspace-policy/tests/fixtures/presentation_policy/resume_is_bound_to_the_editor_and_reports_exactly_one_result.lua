if event.kind=="message.loaded" then
  return {state="requested",command="resume_draft"}
elseif state=="requested" then
  if event.kind=="draft.applied" then return {state="applied",command="wait"} end
  if event.kind=="draft.denied" then return {state="denied",command="wait"} end
  if event.kind=="draft.stale" then return {state="stale",command="wait"} end
end
