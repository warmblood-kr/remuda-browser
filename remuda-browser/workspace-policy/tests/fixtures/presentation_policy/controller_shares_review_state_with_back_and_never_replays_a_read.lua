transitions.idle["review.begin"] = move("confirming", "review.confirm")
local resume = move("done", "review.resume_draft")
transitions.confirming["review.cancelled"] = resume
transitions.fetching["review.failed"] = resume
transitions.viewing["review.closed"] = resume
