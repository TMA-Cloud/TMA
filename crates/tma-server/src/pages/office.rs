//! What `/office/` shows while there is no document editor to show.

pub fn not_running_page() -> &'static str {
    r#"<!DOCTYPE html><html lang="en"><head><meta charset="utf-8"><title>Document editor not running</title>
<meta name="viewport" content="width=device-width, initial-scale=1">
<style>:root{color-scheme:light dark}
body{font-family:-apple-system,BlinkMacSystemFont,'Segoe UI',system-ui,sans-serif;max-width:480px;margin:0 auto;padding:40px 16px;background:#f7f6f3;color:#2b2a26}
h1{font-size:20px}p{color:rgba(43,42,38,.7);line-height:1.55}code{color:inherit}
@media (prefers-color-scheme:dark){body{background:#1b1b19;color:#f5f4f1}p{color:rgba(240,239,233,.62)}}</style>
</head><body><h1>The document editor isn't running</h1>
<p>Your files are safe, and you can still download this one from TMA Cloud. Reload this page to try again.</p>
<p>If you run this server: documents open with the <code>tma-office</code> container. Start it with <code>docker compose up -d</code>, and see why it stopped with <code>docker compose logs tma-office</code>.</p>
</body></html>"#
}
