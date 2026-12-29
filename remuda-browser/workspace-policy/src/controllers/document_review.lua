-- A review is a child flow. The conversation owns focus after review.returned.
local _, transitions, move = ...
local read = move("fetching", "review.read")
local restore = move("done", "review.restore_origin")
transitions.idle["review.begin"] = read
transitions.confirming = {
    ["review.confirmed"] = read,
    ["review.cancelled"] = restore,
}
transitions.fetching = {
    ["review.ready"] = move("viewing", "review.focus_document"),
    ["review.failed"] = restore,
    ["review.closed"] = restore,
    ["review.cancelled"] = restore,
}
transitions.viewing = {["review.closed"] = restore}
