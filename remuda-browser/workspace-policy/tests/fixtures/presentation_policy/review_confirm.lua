if event.kind=='review.begin' then return 'review.confirm'
elseif confirmed then return 'review.read'
elseif ready then return 'review.focus_document'
else return 'review.resume_draft' end
