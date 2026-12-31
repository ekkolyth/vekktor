use crate::{changes, errors::ApiError, git, models::Thread, threads};
use laravel::{
    axum::{body::Body, response::Response},
    db::{self, Json},
    http::{NoContent, Request},
    model::update,
    routing::Params,
    str::Ulid,
    time::SignedDuration,
};
use protocol::{CanvasPage, Entity};

#[derive(Debug, serde::Deserialize, rmcp::schemars::JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(deny_unknown_fields)]
pub struct Screen {
    title: String,
    html: String,
    waiting: bool,
}

fn folder(id: Ulid) -> std::path::PathBuf {
    git::runner_home().join("canvas").join(id.to_string())
}

pub async fn publish(id: Ulid, screen: Screen) -> laravel::Result<()> {
    if screen.html.len() > 8 * 1024 * 1024
        || screen.title.len() > 160
        || screen.title.trim().is_empty()
    {
        return Err(ApiError::Invalid("Invalid Canvas title or size.".into()).into());
    }
    let dir = folder(id);
    platform::private_dir(&dir)?;
    let key = laravel::str::random(48);
    let path = dir.join(&key);
    use std::io::Write;
    platform::private_file()
        .create_new(true)
        .write(true)
        .open(&path)?
        .write_all(screen.html.as_bytes())?;
    let result = db::transaction(async |_| {
        let mut thread = threads::live_thread(id).await?;
        if thread.archived_at.is_some() || threads::active_turn(id).await?.is_none() {
            return Err(missing().into());
        }
        let old = thread.canvas.take();
        let page = CanvasPage {
            title: screen.title,
            url: key.clone(),
            waiting: screen.waiting,
        };
        update!(thread {
            canvas: Some(Json(page)),
            canvas_at: Some(laravel::now().timestamp())
        })
        .await?;
        changes::record(Entity::Thread((&thread).into())).await?;
        Ok(old)
    })
    .await;
    match result {
        Ok(old) => {
            if let Some(old) = old {
                let _ = tokio::fs::remove_file(dir.join(old.url.as_str())).await;
            }
            Ok(())
        }
        Err(e) => {
            let _ = tokio::fs::remove_file(path).await;
            Err(e)
        }
    }
}

fn missing() -> ApiError {
    ApiError::NotFound("Canvas closed.".into())
}

pub async fn clear(thread: &mut Thread) -> laravel::Result<()> {
    if let Some(page) = thread.canvas.take() {
        let path = folder(thread.id).join(&page.url);
        update!(thread {
            canvas: None,
            canvas_at: None
        })
        .await?;
        changes::record(Entity::Thread((&*thread).into())).await?;
        db::after_commit(async move || {
            let _ = tokio::fs::remove_file(path).await;
            Ok(())
        })
        .await?;
    }
    Ok(())
}

pub async fn expire(restart: bool) -> laravel::Result<()> {
    let cutoff = laravel::now().timestamp() - SignedDuration::from_hours(4);
    db::transaction(async |_| {
        for mut thread in Thread::query()
            .filter(!Thread::canvas.is_null())
            .get()
            .await?
        {
            if restart || thread.canvas_at.is_none_or(|at| at <= cutoff) {
                clear(&mut thread).await?;
            }
        }
        Ok(())
    })
    .await
}

pub async fn stop(Params(id): Params<Ulid>, request: Request) -> laravel::Result<NoContent> {
    let body: protocol::CommandOnly = crate::http::input::body(&request)?;
    crate::commands::once(body.command_id, async move {
        let mut thread = threads::live_thread(id).await?;
        clear(&mut thread).await
    })
    .await?;
    Ok(NoContent)
}

async fn checked(id: Ulid, key: &str) -> laravel::Result<Thread> {
    let thread = threads::live_thread(id).await?;
    if thread.archived_at.is_some()
        || !thread.canvas.as_ref().is_some_and(|page| page.url == key)
        || thread
            .canvas_at
            .is_none_or(|at| at + SignedDuration::from_hours(4) <= laravel::now().timestamp())
    {
        return Err(missing().into());
    }
    Ok(thread)
}

pub async fn open(Params((id, key)): Params<(Ulid, String)>) -> laravel::Result<Response> {
    let thread = checked(id, &key).await?;
    let html = tokio::fs::read_to_string(folder(id).join(key))
        .await
        .map_err(|_| missing())?;
    let nonce = laravel::str::random(32);
    let src = html
        .replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    let disabled = if thread.canvas.as_ref().is_some_and(|p| p.waiting) {
        ""
    } else {
        "hidden"
    };
    let body = format!(
        r#"<!doctype html><meta charset="utf-8"><title>Vekktor Canvas</title>
<style>body{{margin:0;font:16px system-ui}}iframe{{border:0;width:100%;height:88vh}}button{{margin:8px;padding:10px}}</style>
<iframe sandbox="allow-scripts" srcdoc="&lt;script nonce=&quot;{nonce}&quot;&gt;addEventListener('click',e=&gt;{{const el=e.target.closest('[data-choice]');if(!el||!e.isTrusted)return; e.preventDefault(); const multi=!!el.closest('[data-multiselect]'); if(!multi)document.querySelectorAll('[data-choice]').forEach(x=&gt;x.style.outline=''); el.style.outline=el.style.outline?'':'3px solid dodgerblue'; parent.postMessage([el.dataset.choice,multi],'*')}});&lt;/script&gt;{src}"></iframe>
<footer {disabled}><button disabled>Submit</button><span></span></footer>
<script nonce="{nonce}">const choices=new Set(),b=document.querySelector('button'),s=document.querySelector('span');onmessage=e=>{{if(e.source!==frames[0])return;const [v,m]=e.data;if(!m)choices.clear();if(choices.has(v))choices.delete(v);else choices.add(v);s.textContent=[...choices].join(', ');b.disabled=!choices.size}};b.onclick=async()=>{{b.disabled=true;try{{const r=await fetch(location.pathname,{{method:'POST',headers:{{'Content-Type':'application/json','X-Canvas':'1'}},body:JSON.stringify({{choices:[...choices]}})}});if(r.ok){{document.body.textContent='Sent to Vekktor';return}}}}finally{{b.disabled=false}}s.textContent='Could not send choices.'}}</script>"#
    );
    Ok(Response::builder().header("Content-Type","text/html; charset=utf-8").header("Cache-Control","no-store").header("Referrer-Policy","no-referrer").header("Content-Security-Policy",format!("default-src 'none'; script-src 'nonce-{nonce}'; style-src 'unsafe-inline'; img-src data:; frame-src 'self'; connect-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'")).body(Body::from(body))?)
}

pub async fn reply(
    Params((id, key)): Params<(Ulid, String)>,
    request: Request,
) -> laravel::Result<NoContent> {
    if request.header("X-Canvas") != Some("1") {
        return Err(missing().into());
    }
    let reply: protocol::CanvasReply = crate::http::input::body(&request)?;
    if reply.choices.is_empty()
        || reply.choices.len() > 100
        || reply.choices.iter().any(|c| c.is_empty() || c.len() > 512)
    {
        return Err(ApiError::Invalid("Invalid choices.".into()).into());
    }
    db::transaction(async |_| {
        let mut thread = checked(id, &key).await?;
        let page = thread
            .canvas
            .as_ref()
            .filter(|p| p.waiting)
            .ok_or_else(missing)?;
        let text = format!(
            "On \"{}\", I chose {}.",
            page.title,
            reply.choices.join(", ")
        );
        let model = thread.model.clone();
        clear(&mut thread).await?;
        threads::send_thread_message(&mut thread, &text, &model, &[]).await?;
        Ok(())
    })
    .await?;
    Ok(NoContent)
}
