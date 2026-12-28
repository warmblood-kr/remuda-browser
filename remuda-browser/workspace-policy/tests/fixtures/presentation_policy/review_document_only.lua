if event.kind=='notification.open' then return 'notification.review' end
if ready then return 'review.document_only' end
return 'review.compose'
