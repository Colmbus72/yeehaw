//! The invite as a page: the Wanted-poster code, "COWPOKE" across the top and
//! the barn's name below, with the cowpoke's head in the middle. A standard QR
//! code at the highest error correction, so the iPhone Camera reads it; the
//! head covers squares the code can afford to lose.

use base64::Engine;

use crate::invite::Invite;

/// Rye (SIL OFL 1.1, assets/invite/OFL-Rye.txt), cut down to ASCII.
const RYE: &[u8] = include_bytes!("../assets/invite/rye-ascii.woff2");

// The cowpoke's head, from the app's BigCowpoke sprite (rows 0-20, mirrored).
pub const HEAD: [&str; 21] = [
    "........KKK..KKK........",
    ".......KhhhKKhhhK.......",
    ".......KhhhhhhhhK.......",
    ".......KhhhhhhhhK.......",
    ".......KnnnnnnnnK.......",
    "KK.....KhhhhhhhhK.....KK",
    "KhK...KKhhhhhhhhKK...KhK",
    "KhhKKKhhhhhhhhhhhhKKKhhK",
    ".KhhhhhhhhhhhhhhhhhhhhK.",
    "..KHHHHHHHHHHHHHHHHHHK..",
    "...KKKKKKKKKKKKKKKKKK...",
    "......KSSSSSSSSSSK......",
    "......KBBBBssBBBBK......",
    ".....KsSeeSssSeeSsK.....",
    ".....KssSSssssSSssK.....",
    "......KqsssSSsssqK......",
    "......KsBBBBBBBBsK......",
    "......KxBxxMMxxBxK......",
    ".......KxxxxxxxxK.......",
    "........KXXXXXXK........",
    "....KKKKrrrrrrrrKKKK....",
];

pub const HEAD_COLORS: [(char, &str); 13] = [
    ('B', "#4a3228"),
    ('H', "#33292a"),
    ('K', "#2b1f2a"),
    ('M', "#6a3a30"),
    ('S', "#bf8a68"),
    ('X', "#8f6a57"),
    ('e', "#2b1f2a"),
    ('h', "#4f4340"),
    ('n', "#7d6247"),
    ('q', "#d98b74"),
    ('r', "#b85a44"),
    ('s', "#e0ad86"),
    ('x', "#ad846b"),
];

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

pub fn html(invite: &Invite, m: &[Vec<bool>], closes: &str) -> String {
    let rows: Vec<String> = m.iter().map(|r| r.iter().map(|&d| if d { '1' } else { '0' }).collect()).collect();
    let colors: serde_json::Map<String, serde_json::Value> =
        HEAD_COLORS.iter().map(|(c, hex)| (c.to_string(), serde_json::Value::from(*hex))).collect();
    let data = serde_json::json!({
        "rows": rows,
        "head": HEAD,
        "colors": colors,
        "barn": invite.barn,
        "link": invite.link(),
    });
    // Inside a <script>, "</" must not close it.
    let data = data.to_string().replace("</", "<\\/");
    let font = base64::engine::general_purpose::STANDARD.encode(RYE);
    TEMPLATE
        .replace("__FONT__", &font)
        .replace("__BARN__", &esc(&invite.barn))
        .replace("__CLOSES__", &esc(closes))
        .replace("__DATA__", &data)
}

const TEMPLATE: &str = r##"<!DOCTYPE html>
<html lang="en"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="referrer" content="no-referrer">
<title>Invite a phone to __BARN__</title>
<style>
  @font-face { font-family: Rye; src: url(data:font/woff2;base64,__FONT__) format("woff2"); }
  :root { color-scheme: light; }
  html, body { margin: 0; height: 100%; background: #efe5d5; color: #3b2a1e;
    font: 15px/1.5 -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif; }
  main { min-height: 100%; display: grid; place-items: center; padding: 32px 20px; box-sizing: border-box; }
  .wrap { width: min(460px, 100%); text-align: center; }
  canvas { width: 100%; height: auto; display: block; border-radius: 6px; image-rendering: pixelated;
    box-shadow: 0 14px 36px rgba(60, 40, 30, .2); }
  h1 { font: 400 26px Rye, Georgia, serif; margin: 26px 0 6px; }
  p { margin: 0 0 6px; color: #685c50; }
  button { margin-top: 14px; font: inherit; color: #3b2a1e; background: transparent;
    border: 1px solid #b89f7e; border-radius: 999px; padding: 7px 16px; cursor: pointer; }
  button:hover { background: #e6d8c2; }
  .small { font-size: 13px; color: #8a7a66; margin-top: 12px; }
</style></head>
<body><main><div class="wrap">
  <canvas id="poster" role="img" aria-label="Invite code for __BARN__"></canvas>
  <h1>Scan to join __BARN__</h1>
  <p>Point your iPhone's camera at the code, or open Cowpoke and tap Add a barn.</p>
  <button id="copy" type="button">Copy the invite link</button>
  <p class="small">Works once, for one phone. Closes at __CLOSES__.</p>
</div></main>
<script>
const D = __DATA__;
const M = D.rows, N = M.length, HEAD = D.head, COL = D.colors;
const isFinder = (x, y) => (x < 7 && y < 7) || (x >= N - 7 && y < 7) || (x < 7 && y >= N - 7);
const HW = HEAD[0].length, HH = HEAD.length;
const hx0 = Math.floor((N - HW) / 2), hy0 = Math.floor((N - HH) / 2);
const inLogo = (x, y) => x >= hx0 - 1 && x < hx0 + HW + 1 && y >= hy0 - 1 && y < hy0 + HH + 1;

function rr(g, x, y, w, h, r) { g.beginPath(); g.roundRect(x, y, w, h, r); g.fill(); }

function draw() {
  const s = 10, pad = 9, W = (N + pad * 2) * s;
  const c = document.getElementById('poster'); c.width = W; c.height = W;
  const g = c.getContext('2d');
  g.fillStyle = '#e9d6b0'; g.fillRect(0, 0, W, W);
  g.fillStyle = '#d8c094'; for (let i = 0; i < 900; i++) g.fillRect((i * 97) % W, (i * 389) % W, 2, 2);
  g.strokeStyle = '#6b4a2a'; g.lineWidth = s * .8; g.strokeRect(s * 1.3, s * 1.3, W - s * 2.6, W - s * 2.6);
  g.fillStyle = '#3b2a1e'; g.textAlign = 'center';
  g.font = `${s * 4.2}px Rye, Georgia, serif`; g.fillText('COWPOKE', W / 2, s * 6.2);
  g.font = `${s * 2.4}px Rye, Georgia, serif`; g.fillText(D.barn, W / 2, W - s * 3.3);
  const o = pad * s;
  g.fillStyle = '#f3e6c8'; rr(g, o - s * 1.5, o - s * 1.5, (N + 3) * s, (N + 3) * s, s * 1.5);
  for (let y = 0; y < N; y++) for (let x = 0; x < N; x++) {
    if (M[y][x] !== '1' || isFinder(x, y) || inLogo(x, y)) continue;
    g.fillStyle = '#3b2a1e'; g.beginPath(); g.arc(o + (x + .5) * s, o + (y + .5) * s, s * .46, 0, 7); g.fill();
  }
  for (const [fx, fy] of [[0, 0], [N - 7, 0], [0, N - 7]]) {
    const x = o + fx * s, y = o + fy * s;
    g.fillStyle = '#3b2a1e'; rr(g, x, y, 7 * s, 7 * s, s * 1.6);
    g.fillStyle = '#f3e6c8'; rr(g, x + s, y + s, 5 * s, 5 * s, s * 1.1);
    g.fillStyle = '#3b2a1e'; rr(g, x + 2 * s, y + 2 * s, 3 * s, 3 * s, s * .8);
  }
  HEAD.forEach((row, j) => [...row].forEach((ch, i) => {
    if (ch === '.' || !COL[ch]) return;
    g.fillStyle = COL[ch]; g.fillRect(o + (hx0 + i) * s, o + (hy0 + j) * s, s, s);
  }));
  document.body.dataset.ready = '1';
}

document.getElementById('copy').addEventListener('click', async (e) => {
  try { await navigator.clipboard.writeText(D.link); e.target.textContent = 'Copied'; }
  catch { prompt('Copy the invite link:', D.link); }
});
document.fonts.load('20px Rye').finally(draw);
</script></body></html>
"##;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_head_is_one_rectangle_of_known_colours() {
        assert!(HEAD.iter().all(|r| r.chars().count() == HEAD[0].len()));
        let known: Vec<char> = HEAD_COLORS.iter().map(|(c, _)| *c).collect();
        assert!(HEAD.iter().flat_map(|r| r.chars()).all(|c| c == '.' || known.contains(&c)));
    }

    #[test]
    fn the_page_cannot_be_broken_out_of() {
        let inv = Invite {
            barn: "</script><b>x".into(),
            host: std::net::Ipv4Addr::LOCALHOST,
            user: "u".into(),
            ssh_port: 22,
            host_key: "k".into(),
            join_port: 1,
            code: "abcdefghijklmnopqrst".into(),
        };
        let page = html(&inv, &[vec![true]], "10:00");
        assert!(!page.contains("</script><b>"));
        assert!(page.contains("&lt;/script&gt;&lt;b&gt;x"));
    }
}
