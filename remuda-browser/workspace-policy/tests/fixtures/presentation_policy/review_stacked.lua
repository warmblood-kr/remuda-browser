if event.kind=='notification.open' then return 'notification.review' end
if ready then return {version=1,layout={split='vertical',children={panes.chat,panes.document},chat_percent=45},focus=panes.chat,back='restore_origin'} end
return 'review.compose'
