if event.kind == "session.open" and not event.compact then return "session.open_chat" end
if event.kind == "drive.open" then return "document.focus" end
if event.kind == "notification.open" then return "notification.session_chat" end
if event.kind == "review.begin" then return "review.compose" end
if event.kind == "review.ready" then return "review.document_only" end
