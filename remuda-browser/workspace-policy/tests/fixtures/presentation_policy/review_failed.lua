if event.kind=='review.begin' then return 'review.confirm'
elseif confirmed then return 'review.read'
elseif event.kind=='review.failed' then return 'review.resume_draft' end
