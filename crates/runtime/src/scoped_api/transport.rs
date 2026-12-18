//! Keep a route's execution through the last poll, including body polling
//! after the HTTP handler has returned and WS futures resumed on another task.
use super::*;
use crate::{PluginHttpBody, PluginHttpResponse};
use std::task::Poll;

impl ScopedHostApi {
    pub(super) fn bound_http_handler(
        &self,
        cap: String,
        handler: PluginRouteHandler,
    ) -> PluginRouteHandler {
        let api = self.clone();
        Arc::new(move |req| {
            let (api, cap, handler) = (api.clone(), cap.clone(), handler.clone());
            Box::pin(async move {
                let Ok(binding) = api
                    .kernel
                    .events()
                    .bind_execution(api.scope(), &req.principal)
                else {
                    return PluginHttpResponse::error(403, "forbidden");
                };
                let tenant = req.principal.tenant_id.clone();
                let mut response = binding
                    .run(async {
                        if api.check_operation(&req.principal, &cap).await.is_err() {
                            return PluginHttpResponse::error(403, "forbidden");
                        }
                        let result = handler(req).await;
                        if api.manifest.runtime.parallel
                            && api.require_capability(&tenant, &cap).is_err()
                        {
                            return PluginHttpResponse::error(403, "forbidden");
                        }
                        result
                    })
                    .await;
                if let PluginHttpBody::Stream(mut stream) = response.body {
                    let mut active = Some(binding);
                    response.body =
                        PluginHttpBody::Stream(Box::pin(futures::stream::poll_fn(move |cx| {
                            let Some(lease) = &active else {
                                return Poll::Ready(None);
                            };
                            let next = lease.select(|| {
                                if api.require_capability(&tenant, &cap).is_err() {
                                    return Poll::Ready(Some(Err(
                                        "stream permission revoked".into()
                                    )));
                                }
                                stream.as_mut().poll_next(cx)
                            });
                            if matches!(next, Poll::Ready(None | Some(Err(_)))) {
                                active = None;
                            }
                            next
                        })));
                }
                response
            })
        })
    }

    pub(super) fn bound_ws_handler(
        &self,
        cap: String,
        handler: ScopedWsHandler,
    ) -> ScopedWsHandler {
        let api = self.clone();
        Arc::new(move |session| {
            let (api, cap, handler) = (api.clone(), cap.clone(), handler.clone());
            Box::pin(async move {
                let Ok(binding) = api
                    .kernel
                    .events()
                    .bind_execution(api.scope(), &session.principal)
                else {
                    return;
                };
                binding
                    .run(async {
                        if api.check_operation(&session.principal, &cap).await.is_err() {
                            return;
                        }
                        let tenant = session.principal.tenant_id.clone();
                        let mut pending = handler(session);
                        std::future::poll_fn(move |cx| {
                            if api.require_capability(&tenant, &cap).is_err() {
                                return Poll::Ready(());
                            }
                            pending.as_mut().poll(cx)
                        })
                        .await
                    })
                    .await
            })
        })
    }
}
