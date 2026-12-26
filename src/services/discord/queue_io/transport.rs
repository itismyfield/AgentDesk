use super::*;

#[cfg(test)]
mod tests;

#[derive(Clone, Copy)]
pub struct IntakeDeps<'a> {
    pub http: &'a Arc<serenity::http::Http>,
    pub cache: Option<&'a Arc<serenity::cache::Cache>>,
    pub ctx_for_chained_dispatch: Option<&'a serenity::Context>,
    pub shared: &'a Arc<SharedData>,
    pub token: &'a str,
}

pub struct QueueTransport<'a> {
    http: Arc<serenity::Http>,
    ctx: Option<&'a serenity::Context>,
    token: &'a str,
}

impl<'a> QueueTransport<'a> {
    pub fn for_command(data: &'a Data, ctx: &'a serenity::Context) -> Self {
        let http = data.shared.provider_http(ctx);
        let ctx = data
            .shared
            .http
            .cached_serenity_ctx
            .get()
            .or_else(|| Arc::ptr_eq(&http, &ctx.http).then_some(ctx));
        Self {
            http,
            ctx,
            token: &data.token,
        }
    }

    pub fn from_runtime(shared: &'a SharedData) -> Option<Self> {
        Some(Self {
            http: shared.serenity_http_or_token_fallback()?,
            ctx: shared.http.cached_serenity_ctx.get(),
            token: shared.http.cached_bot_token.get()?,
        })
    }

    pub fn intake_deps<'b>(&'b self, shared: &'b Arc<SharedData>) -> IntakeDeps<'b> {
        IntakeDeps {
            http: &self.http,
            cache: self.ctx.map(|ctx| &ctx.cache),
            ctx_for_chained_dispatch: self.ctx,
            shared,
            token: self.token,
        }
    }
}
