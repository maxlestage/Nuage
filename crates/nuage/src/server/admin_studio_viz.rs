//! What the data studio draws: its icons, its stylesheet, the diagram of the
//! tables and their relations, charts of a result (bars, a line, a ring),
//! histograms. Inline SVG and CSS only: the console runs no script, and a
//! choice between charts is a radio button and a CSS rule.

use std::collections::VecDeque;
use std::fmt::Write as _;

use super::esc;

/// An icon (24×24, stroked), sized to the text around it.
pub(super) fn icon(name: &str) -> String {
    let paths = match name {
        "table" => r#"<rect x="3" y="4" width="18" height="16" rx="2"/><path d="M3 10h18M9 4v16"/>"#,
        "key" => r#"<circle cx="8" cy="15" r="4"/><path d="m10.8 12.2 8.2-8.2M17 6l2 2M15 8l2 2"/>"#,
        "link" => {
            r#"<path d="M10 14a4 4 0 0 0 5.7 0l3-3a4 4 0 0 0-5.7-5.7l-1 1"/><path d="M14 10a4 4 0 0 0-5.7 0l-3 3a4 4 0 0 0 5.7 5.7l1-1"/>"#
        }
        "edit" => r#"<path d="M4 20h4L19 9l-4-4L4 16z"/>"#,
        "trash" => r#"<path d="M4 7h16M10 11v6M14 11v6M6 7l1 13h10l1-13M9 7V4h6v3"/>"#,
        "download" => r#"<path d="M12 4v11M7 10l5 5 5-5M5 20h14"/>"#,
        "upload" => r#"<path d="M12 20V9M7 14l5-5 5 5M5 4h14"/>"#,
        "plus" => r#"<path d="M12 5v14M5 12h14"/>"#,
        "search" => r#"<circle cx="11" cy="11" r="7"/><path d="m20 20-3.5-3.5"/>"#,
        "chart" => r#"<path d="M4 20V10M10 20V4M16 20v-7M2 20h20"/>"#,
        "code" => r#"<path d="m8 8-4 4 4 4M16 8l4 4-4 4"/>"#,
        "columns" => r#"<rect x="3" y="4" width="18" height="16" rx="2"/><path d="M9 4v16M15 4v16"/>"#,
        "diagram" => {
            r#"<rect x="3" y="3" width="7" height="6" rx="1"/><rect x="14" y="15" width="7" height="6" rx="1"/><path d="M6.5 9v4a2 2 0 0 0 2 2H14"/>"#
        }
        "copy" => {
            r#"<rect x="8" y="8" width="12" height="12" rx="2"/><path d="M16 8V5a1 1 0 0 0-1-1H5a1 1 0 0 0-1 1v10a1 1 0 0 0 1 1h3"/>"#
        }
        "filter" => r#"<path d="M3 5h18l-7 8v6l-4 2v-8z"/>"#,
        "database" => {
            r#"<ellipse cx="12" cy="5" rx="8" ry="3"/><path d="M4 5v14c0 1.7 3.6 3 8 3s8-1.3 8-3V5M4 12c0 1.7 3.6 3 8 3s8-1.3 8-3"/>"#
        }
        "arrow" => r#"<path d="M5 12h14M13 6l6 6-6 6"/>"#,
        "back" => r#"<path d="M19 12H5M11 6l-6 6 6 6"/>"#,
        "sparkle" => {
            r#"<path d="M12 3v4M12 17v4M3 12h4M17 12h4M6 6l2.5 2.5M15.5 15.5 18 18M6 18l2.5-2.5M15.5 8.5 18 6"/>"#
        }
        "rows" => r#"<path d="M3 6h18M3 12h18M3 18h18"/>"#,
        "play" => r#"<path d="M7 4l13 8-13 8z"/>"#,
        _ => r#"<circle cx="12" cy="12" r="8"/>"#,
    };
    format!(r#"<svg class="i" viewBox="0 0 24 24" aria-hidden="true">{paths}</svg>"#)
}

/// The colors of series, readable in both themes.
const PALETTE: [&str; 12] = [
    "#0ea5e9", "#8b5cf6", "#10b981", "#f59e0b", "#ef4444", "#ec4899", "#14b8a6", "#6366f1", "#84cc16", "#f97316",
    "#06b6d4", "#a855f7",
];

/// The studio's stylesheet (after the console's, with its colors).
pub(crate) const CSS: &str = r#"
.i{width:1.05em;height:1.05em;fill:none;stroke:currentColor;stroke-width:2;stroke-linecap:round;stroke-linejoin:round;vertical-align:-.17em;flex:none}
.btn{display:inline-flex;align-items:center;gap:.4rem;font-weight:600;border-radius:9px;padding:.45rem .8rem;background:var(--btn);color:var(--on-btn);text-decoration:none;border:1px solid transparent;line-height:1.25;white-space:nowrap}
.btn:hover{filter:brightness(1.08)}.btn.ghost,.ghost-btn{background:var(--card);color:var(--fg);border:1px solid var(--line2)}.btn.ghost:hover,.ghost-btn:hover{border-color:var(--accent);color:var(--accent);filter:none}
.btn.off{opacity:.4;pointer-events:none}.btn.small{padding:.25rem .55rem;font-size:.85rem}button.ghost-btn{display:inline-flex;align-items:center;gap:.4rem}
.studio{--side:16rem}.shell{display:grid;gap:1rem;align-items:start}
@media (min-width:960px){.shell{grid-template-columns:var(--side) minmax(0,1fr)}}.shell>*{min-width:0}
.side{position:sticky;top:.75rem;background:var(--card);border:1px solid var(--line);border-radius:14px;padding:.6rem;box-shadow:var(--shadow);max-height:calc(100vh - 1.5rem);display:flex;flex-direction:column;gap:.5rem}
.side h3{margin:.2rem .3rem;font-size:.75rem;letter-spacing:.06em;text-transform:uppercase;color:var(--muted)}
.side form input{padding:.35rem .55rem;font-size:.9rem}.side ul{list-style:none;margin:0;padding:0;overflow:auto;display:grid;gap:1px}
.side li a{display:grid;grid-template-columns:auto 1fr auto;gap:.15rem .45rem;align-items:center;padding:.35rem .45rem;border-radius:8px;color:var(--fg);text-decoration:none;font-size:.9rem}
.side li a:hover{background:var(--card2)}.side li a[aria-current]{background:color-mix(in srgb,var(--accent) 14%,var(--card));color:var(--accent)}
.side li .nm{overflow:hidden;text-overflow:ellipsis;white-space:nowrap;font-family:ui-monospace,SFMono-Regular,Menlo,monospace;font-size:.86rem}.side li .ct{color:var(--muted);font-size:.78rem;font-variant-numeric:tabular-nums}
.side li .gauge{grid-column:2/4;height:3px;border-radius:3px;background:var(--bg2);overflow:hidden}.side li .gauge span{display:block;height:100%;background:color-mix(in srgb,var(--accent) 60%,transparent)}
details.side-phone{background:var(--card);border:1px solid var(--line);border-radius:12px;padding:.5rem .75rem}details.side-phone summary{cursor:pointer;font-weight:600;display:flex;align-items:center;gap:.4rem}
details.side-phone ul{list-style:none;padding:0;margin:.5rem 0 0;display:grid;gap:.15rem;max-height:55vh;overflow:auto}details.side-phone li a{display:flex;justify-content:space-between;gap:.5rem;padding:.4rem .3rem;color:var(--fg);text-decoration:none;border-bottom:1px solid var(--line)}
.topbar{display:flex;flex-wrap:wrap;gap:.4rem;align-items:center;margin:.1rem 0 .9rem}.topbar .sp{flex:1}
.seg2{display:inline-flex;flex-wrap:wrap;gap:2px;padding:3px;border:1px solid var(--line);border-radius:11px;background:var(--bg2)}
.seg2 a{display:inline-flex;align-items:center;gap:.35rem;padding:.35rem .7rem;border-radius:8px;color:var(--muted);text-decoration:none;font-weight:600;font-size:.9rem}.seg2 a:hover{color:var(--fg)}
.seg2 a[aria-current]{background:var(--card);color:var(--accent);box-shadow:0 0 0 1px var(--line2),var(--shadow)}
.hero{display:flex;flex-wrap:wrap;gap:.5rem 1rem;align-items:center;justify-content:space-between;margin:.2rem 0 .8rem}.hero h2{margin:0;font-size:1.35rem;display:flex;align-items:center;gap:.5rem;font-family:ui-monospace,SFMono-Regular,Menlo,monospace;overflow-wrap:anywhere}
.stats{display:flex;flex-wrap:wrap;gap:.35rem}.stat{display:inline-flex;align-items:baseline;gap:.3rem;padding:.2rem .6rem;border-radius:999px;background:var(--card);border:1px solid var(--line);font-size:.85rem;color:var(--muted)}.stat b{color:var(--fg);font-variant-numeric:tabular-nums}
.panel{background:var(--card);border:1px solid var(--line);border-radius:14px;padding:.9rem 1rem;box-shadow:var(--shadow);margin:.75rem 0}.panel>h3{margin:0 0 .6rem;font-size:1rem;display:flex;align-items:center;gap:.45rem}
.ty{display:inline-block;font:600 .7rem/1.5 ui-monospace,SFMono-Regular,Menlo,monospace;padding:0 .4rem;border-radius:6px;border:1px solid;white-space:nowrap;vertical-align:.1em}
.ty-num{color:#0284c7;border-color:color-mix(in srgb,#0284c7 35%,transparent);background:color-mix(in srgb,#0284c7 9%,transparent)}
.ty-text{color:#059669;border-color:color-mix(in srgb,#059669 35%,transparent);background:color-mix(in srgb,#059669 9%,transparent)}
.ty-bool{color:#7c3aed;border-color:color-mix(in srgb,#7c3aed 35%,transparent);background:color-mix(in srgb,#7c3aed 9%,transparent)}
.ty-time{color:#d97706;border-color:color-mix(in srgb,#d97706 35%,transparent);background:color-mix(in srgb,#d97706 9%,transparent)}
.ty-json{color:#db2777;border-color:color-mix(in srgb,#db2777 35%,transparent);background:color-mix(in srgb,#db2777 9%,transparent)}
.ty-other{color:var(--muted);border-color:var(--line2)}
:root[data-theme=dark] .ty-num{color:#38bdf8}:root[data-theme=dark] .ty-text{color:#34d399}:root[data-theme=dark] .ty-bool{color:#a78bfa}:root[data-theme=dark] .ty-time{color:#fbbf24}:root[data-theme=dark] .ty-json{color:#f472b6}
@media (prefers-color-scheme:dark){:root:not([data-theme=light]) .ty-num{color:#38bdf8}:root:not([data-theme=light]) .ty-text{color:#34d399}:root:not([data-theme=light]) .ty-bool{color:#a78bfa}:root:not([data-theme=light]) .ty-time{color:#fbbf24}:root:not([data-theme=light]) .ty-json{color:#f472b6}}
.filters{display:flex;flex-wrap:wrap;gap:.5rem;align-items:end}.filters label{display:grid;gap:.15rem;flex:0 1 auto}.filters label.grow{flex:1 1 18rem}
.studio label>span,.filters label span{font-size:.75rem;color:var(--muted);font-weight:600;letter-spacing:.02em}
.filters input[name=where]{font-family:ui-monospace,SFMono-Regular,Menlo,monospace}
.actions{display:flex;flex-wrap:wrap;gap:.4rem;align-items:center;margin:.6rem 0}.actions>*{flex:0 0 auto}
details.menu{position:relative;display:inline-block}details.menu summary{list-style:none;cursor:pointer}details.menu summary::-webkit-details-marker{display:none}
details.menu .pop{position:absolute;z-index:5;top:calc(100% + .3rem);left:0;min-width:16rem;max-width:min(92vw,30rem);background:var(--card);border:1px solid var(--line2);border-radius:12px;box-shadow:0 18px 40px -18px rgba(0,0,0,.45);padding:.35rem;display:grid}
details.menu .pop a{padding:.45rem .6rem;border-radius:8px;color:var(--fg);text-decoration:none;display:flex;gap:.5rem;align-items:center;font-size:.9rem}details.menu .pop a:hover{background:var(--card2)}details.menu .pop small{color:var(--muted)}
.gridwrap{overflow:auto;max-height:72vh;background:var(--card);border:1px solid var(--line);border-radius:12px;box-shadow:var(--shadow)}
table.grid-table{border-collapse:separate;border-spacing:0;width:100%;font-size:.9rem}
.grid-table thead th{position:sticky;top:0;z-index:2;background:var(--card2);border-bottom:1px solid var(--line2);vertical-align:bottom;padding:.45rem .7rem}
.grid-table th a{color:var(--fg);text-decoration:none;display:grid;gap:.15rem;justify-items:start}.grid-table th a:hover{color:var(--accent)}.grid-table th .arrow{color:var(--accent)}
.grid-table td{border-bottom:1px solid var(--line);padding:.4rem .7rem;max-width:22rem;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.grid-table tbody tr:nth-child(even) td{background:color-mix(in srgb,var(--card2) 70%,transparent)}.grid-table tbody tr:hover td{background:color-mix(in srgb,var(--accent) 7%,var(--card))}
.grid-table td.pick,.grid-table th.pick{width:2.4rem;text-align:center;position:sticky;left:0;z-index:1;background:inherit}.grid-table thead th.pick{z-index:3}
.grid-table input[type=checkbox]{width:1.15rem;height:1.15rem;accent-color:var(--accent)}
.grid-table td.n{text-align:right;font-variant-numeric:tabular-nums}.grid-table td.mono{font-family:ui-monospace,SFMono-Regular,Menlo,monospace;font-size:.82rem;color:var(--muted)}
.null{display:inline-block;font:600 .7rem/1.4 ui-monospace,SFMono-Regular,Menlo,monospace;color:var(--muted);border:1px dashed var(--line2);border-radius:5px;padding:0 .3rem}
.yes,.no{display:inline-flex;align-items:center;gap:.2rem;font-weight:600;font-size:.82rem}.yes{color:var(--ok)}.no{color:var(--bad)}
a.key{font-weight:700;text-decoration:none;display:inline-flex;gap:.3rem;align-items:center}a.fk{text-decoration:none;display:inline-flex;gap:.25rem;align-items:center;border-bottom:1px dotted var(--accent)}
.pager{display:flex;flex-wrap:wrap;gap:.35rem;align-items:center;justify-content:center;text-align:center;margin:.6rem 0}.pager span.at{padding:0 .5rem;line-height:1.25}
@media (max-width:700px){.pager .edge{display:none}.filters label{flex:1 1 45%}.filters label.grow{flex-basis:100%}.studio input,.studio select,.studio textarea{font-size:16px}}
.sr{position:absolute;width:1px;height:1px;overflow:hidden;clip:rect(0 0 0 0)}.danger-zone{display:flex;flex-wrap:wrap;gap:.6rem;align-items:center;margin:.6rem 0}.danger-zone>*{flex:0 0 auto}.danger-text{color:var(--bad)!important}
.check{display:inline-flex;align-items:center;gap:.35rem;font-weight:400}.check input{width:auto;accent-color:var(--accent)}
.rowgrid{display:grid;gap:.8rem}@media (min-width:760px){.rowgrid{grid-template-columns:1fr 1fr}.rowgrid .wide{grid-column:1/-1}}
.field{display:grid;gap:.3rem;padding:.6rem .7rem;border:1px solid var(--line);border-radius:12px;background:var(--card)}.field label.f{display:flex;flex-wrap:wrap;gap:.35rem;align-items:center;font-weight:700;font-family:ui-monospace,SFMono-Regular,Menlo,monospace}
.field small.flags{color:var(--muted);font-weight:400;font-family:system-ui,-apple-system,sans-serif}.field .null-tick{color:var(--muted);font-size:.85rem}.field .goto{font-size:.85rem}
.refs{display:grid;gap:.35rem;margin:0;padding:0;list-style:none}.refs li{display:flex;flex-wrap:wrap;gap:.4rem;align-items:center;padding:.45rem .6rem;border:1px solid var(--line);border-radius:10px;background:var(--card)}
.dangers{display:grid;gap:.75rem;padding:.8rem;border:1px solid color-mix(in srgb,var(--bad) 40%,var(--line));border-radius:12px;background:color-mix(in srgb,var(--bad) 4%,var(--card))}.dangers label{display:grid;gap:.15rem}
.checks{display:flex;flex-wrap:wrap;gap:.35rem .9rem;margin:.5rem 0}.studio .row label{display:grid;gap:.15rem}.studio .row label.check{display:inline-flex}
td.num,th.num{text-align:right;font-variant-numeric:tabular-nums}
.tcards{display:grid;grid-template-columns:repeat(auto-fill,minmax(min(100%,15.5rem),1fr));gap:.65rem}
a.tcard{display:grid;gap:.35rem;padding:.75rem .85rem;border:1px solid var(--line);border-radius:14px;background:var(--card);color:var(--fg);text-decoration:none;box-shadow:var(--shadow)}a.tcard:hover{border-color:var(--accent)}
a.tcard .t{display:flex;align-items:center;gap:.45rem;font-weight:700;font-family:ui-monospace,SFMono-Regular,Menlo,monospace;overflow-wrap:anywhere}a.tcard .m{display:flex;gap:.6rem;color:var(--muted);font-size:.82rem;flex-wrap:wrap}
.meter{height:6px;border-radius:6px;background:var(--bg2);overflow:hidden}.meter span{display:block;height:100%;background:linear-gradient(90deg,var(--accent),color-mix(in srgb,var(--accent) 55%,#a855f7))}
.profile{display:grid;grid-template-columns:repeat(auto-fill,minmax(min(100%,18rem),1fr));gap:.75rem}.profile section{margin:0}.profile h3{margin:0 0 .4rem;font-size:1rem;display:flex;flex-wrap:wrap;gap:.4rem;align-items:center;overflow-wrap:anywhere}
.profile .mini{grid-template-columns:auto 1fr;gap:.2rem .6rem}.profile .mini dd{overflow-wrap:anywhere}
.bar{height:.5rem;border-radius:9px;background:var(--bg2);overflow:hidden;margin:.2rem 0 .5rem}.bar span{display:block;height:100%;background:var(--accent)}
.bars{list-style:none;margin:.6rem 0 0;padding:0;display:grid;gap:.35rem}.bars li{display:grid;grid-template-columns:minmax(3.5rem,8rem) 1fr auto;gap:.5rem;align-items:center;font-size:.85rem}
.bars .label{overflow:hidden;text-overflow:ellipsis;white-space:nowrap}.bars .track{height:.75rem;border-radius:9px;background:var(--bg2);overflow:hidden}.bars .track span{display:block;height:100%;border-radius:9px}.bars .n{font-variant-numeric:tabular-nums;color:var(--muted)}
svg.hist{width:100%;height:auto;display:block;margin-top:.5rem}svg.hist rect{fill:color-mix(in srgb,var(--accent) 75%,transparent)}svg.hist text{fill:var(--muted);font:10px ui-monospace,SFMono-Regular,Menlo,monospace}
.viz{border:1px solid var(--line);border-radius:14px;background:var(--card);padding:.7rem .9rem;margin:.75rem 0;box-shadow:var(--shadow)}.viz>h4{margin:0 0 .5rem;font-size:.95rem}
.viz>input{position:absolute;opacity:0;pointer-events:none}.viz .tabs3{display:inline-flex;gap:2px;padding:3px;border:1px solid var(--line);border-radius:10px;background:var(--bg2);margin-bottom:.6rem}
.viz .tabs3 label{padding:.25rem .65rem;border-radius:7px;font-weight:600;font-size:.85rem;color:var(--muted);cursor:pointer}
.viz .v-line,.viz .v-ring{display:none}.viz>input.c-line:checked~.v-bars,.viz>input.c-ring:checked~.v-bars{display:none}.viz>input.c-line:checked~.v-line{display:block}.viz>input.c-ring:checked~.v-ring{display:flex}
.viz>input.c-bars:checked~.tabs3 .l-bars,.viz>input.c-line:checked~.tabs3 .l-line,.viz>input.c-ring:checked~.tabs3 .l-ring{background:var(--card);color:var(--accent);box-shadow:0 0 0 1px var(--line2)}
.viz>input:focus-visible~.tabs3{outline:2px solid var(--accent);outline-offset:2px}
svg.line{width:100%;height:auto;display:block}svg.line .grid{stroke:var(--line);stroke-width:1}svg.line .area{fill:color-mix(in srgb,var(--accent) 14%,transparent)}svg.line .ln{fill:none;stroke:var(--accent);stroke-width:2.5;stroke-linejoin:round}svg.line circle{fill:var(--card);stroke:var(--accent);stroke-width:2}svg.line text{fill:var(--muted);font:11px ui-monospace,SFMono-Regular,Menlo,monospace}
.ring{display:flex;flex-wrap:wrap;gap:1rem;align-items:center}.ring svg{width:12rem;height:12rem;flex:none}.ring ul{list-style:none;margin:0;padding:0;display:grid;gap:.3rem;font-size:.88rem}.ring li{display:flex;gap:.45rem;align-items:center}.ring .sw{width:.8rem;height:.8rem;border-radius:3px;flex:none}.ring .pc{color:var(--muted);font-variant-numeric:tabular-nums}
.diagram{overflow:auto;border:1px solid var(--line);border-radius:14px;background:radial-gradient(circle at 1px 1px,var(--line) 1px,transparent 0) 0 0/18px 18px,var(--bg2);box-shadow:var(--shadow);max-height:78vh}
.diagram svg{display:block}.diagram .box{fill:var(--card);stroke:var(--line2);stroke-width:1.2}.diagram a:hover .box{stroke:var(--accent);stroke-width:2}.diagram .head{fill:color-mix(in srgb,var(--accent) 13%,var(--card))}.diagram .focus .box{stroke:var(--accent);stroke-width:2.4}
.diagram .tn{font:700 13px ui-monospace,SFMono-Regular,Menlo,monospace;fill:var(--fg)}.diagram .tr{font:11px system-ui,sans-serif;fill:var(--muted)}.diagram .cn{font:12px ui-monospace,SFMono-Regular,Menlo,monospace;fill:var(--fg)}.diagram .ct{font:10.5px ui-monospace,SFMono-Regular,Menlo,monospace;fill:var(--muted)}.diagram .pk{fill:#d97706}.diagram .fkm{fill:var(--accent)}
.diagram .edge{fill:none;stroke:var(--accent);stroke-width:1.6;opacity:.8}.diagram .edge.guess{stroke-dasharray:5 4;opacity:.6}.diagram .tip{fill:var(--accent)}.diagram .sep{stroke:var(--line);stroke-width:1}
.legend{display:flex;flex-wrap:wrap;gap:.8rem;font-size:.85rem;color:var(--muted);margin:.5rem 0}.legend span{display:inline-flex;gap:.35rem;align-items:center}.legend i{display:inline-block;width:1.6rem;border-top:2px solid var(--accent)}.legend i.guess{border-top-style:dashed}
details.aside,details.chart{margin:.75rem 0;border:1px solid var(--line);border-radius:12px;padding:.45rem .85rem;background:var(--card)}details.aside summary,details.chart summary{cursor:pointer;font-weight:600}
.history{margin:.4rem 0;padding-left:1.2rem}.history li{margin:.2rem 0}.history a{text-decoration:none}.chips{display:flex;flex-wrap:wrap;gap:.3rem}
.export{margin:.4rem 0;align-items:center}.export>*{flex:0 0 auto}pre.ddl{user-select:all;white-space:pre;font-size:.85rem;line-height:1.55}
.newtable td{padding:.3rem .4rem}.newtable td input:not([type=checkbox]):not([type=radio]),.newtable select{min-width:8rem}.newtable input[type=radio],.newtable input[type=checkbox]{width:1.15rem;height:1.15rem}
.crumbs{margin:.1rem 0 .4rem;display:flex;flex-wrap:wrap;gap:.35rem;align-items:center;color:var(--muted);font-size:.9rem}
.import textarea{min-height:10rem}.ok-col{color:var(--ok);font-weight:600}.no-col{color:var(--bad);font-weight:600}
.side li.fam details>summary{list-style:none;cursor:pointer;display:flex;justify-content:space-between;align-items:center;padding:.4rem .45rem .2rem;font:700 .72rem/1.3 system-ui,sans-serif;letter-spacing:.06em;text-transform:uppercase;color:var(--muted)}.side li.fam details>summary::-webkit-details-marker{display:none}
.side li.fam details>summary::before{content:"▸";margin-right:.35rem;transition:transform .15s}.side li.fam details[open]>summary::before{transform:rotate(90deg)}.side li.fam details>summary .fn{flex:1}.side li.fam ul{padding-left:.35rem}
details.side-phone li.fam-h{margin-top:.6rem;font:700 .75rem/1.3 system-ui,sans-serif;letter-spacing:.06em;text-transform:uppercase;color:var(--muted)}
.famnav{display:flex;flex-wrap:wrap;gap:.4rem;margin:.75rem 0}.famnav a{display:inline-flex;gap:.4rem;align-items:baseline;padding:.35rem .7rem;border:1px solid var(--line);border-radius:999px;background:var(--card);color:var(--fg);text-decoration:none;font-size:.88rem}.famnav a:hover{border-color:var(--accent);color:var(--accent)}.famnav a span{color:var(--muted);font-size:.8rem}
h3.famh{display:flex;flex-wrap:wrap;align-items:center;gap:.5rem;margin:1.4rem 0 0;font-size:1.05rem;font-family:ui-monospace,SFMono-Regular,Menlo,monospace;scroll-margin-top:1rem}
@media (max-width:959px){.side{display:none}}@media (min-width:960px){details.side-phone{display:none}}
.main{min-width:0}
"#;

/// The family of a type's badge.
pub(super) fn type_badge(sql_type: &str) -> String {
    let t = sql_type.to_ascii_lowercase();
    let family = match t.as_str() {
        "smallint" | "integer" | "bigint" | "real" | "double precision" | "bigserial" | "serial" => "num",
        "text" => "text",
        "boolean" => "bool",
        "timestamp" | "timestamptz" | "date" | "time" => "time",
        "jsonb" => "json",
        _ => "other",
    };
    let short = match t.as_str() {
        "double precision" => "double",
        "timestamptz" => "timestamptz",
        other => other,
    };
    format!(r#"<span class="ty ty-{family}">{}</span>"#, esc(short))
}

// ---------------------------------------------------------------------------
// The diagram
// ---------------------------------------------------------------------------

/// A table of the diagram.
pub(super) struct Node {
    pub name: String,
    pub rows: i64,
    /// Name, type, primary key, points to another table.
    pub columns: Vec<(String, String, bool, bool)>,
    pub href: String,
}

/// A relation: from a column of a table to a column of another.
pub(super) struct Edge {
    pub from: String,
    pub from_col: String,
    pub to: String,
    pub to_col: String,
    /// Guessed from the column's name, not declared with `REFERENCES`.
    pub guessed: bool,
}

const BOX_W: f64 = 236.0;
const HEAD_H: f64 = 38.0;
const COL_H: f64 = 21.0;
const MAX_COLS: usize = 12;
const GAP_X: f64 = 96.0;
const GAP_Y: f64 = 46.0;
const PAD: f64 = 24.0;

fn shown_columns(n: &Node) -> usize {
    n.columns.len().min(MAX_COLS) + usize::from(n.columns.len() > MAX_COLS)
}

fn box_h(n: &Node) -> f64 {
    HEAD_H + COL_H * shown_columns(n) as f64 + 8.0
}

fn cut(s: &str, max: usize) -> String {
    if s.chars().count() <= max { s.to_owned() } else { format!("{}…", s.chars().take(max - 1).collect::<String>()) }
}

/// The order of the tables: those linked together side by side, the most
/// linked first.
fn order(nodes: &[Node], edges: &[Edge]) -> Vec<usize> {
    let index = |name: &str| nodes.iter().position(|n| n.name == name);
    let mut next: Vec<Vec<usize>> = vec![Vec::new(); nodes.len()];
    for e in edges {
        if let (Some(a), Some(b)) = (index(&e.from), index(&e.to))
            && a != b
        {
            next[a].push(b);
            next[b].push(a);
        }
    }
    let mut by_degree: Vec<usize> = (0..nodes.len()).collect();
    by_degree.sort_by(|a, b| next[*b].len().cmp(&next[*a].len()).then(nodes[*a].name.cmp(&nodes[*b].name)));
    let mut seen = vec![false; nodes.len()];
    let mut out = Vec::with_capacity(nodes.len());
    for start in by_degree {
        if seen[start] {
            continue;
        }
        let mut queue = VecDeque::from([start]);
        seen[start] = true;
        while let Some(n) = queue.pop_front() {
            out.push(n);
            let mut around = next[n].clone();
            around.sort_by(|a, b| next[*b].len().cmp(&next[*a].len()));
            for m in around {
                if !seen[m] {
                    seen[m] = true;
                    queue.push_back(m);
                }
            }
        }
    }
    out
}

/// The diagram of `nodes` and `edges`, as SVG. `focus`: a table, put in the
/// middle, those it points to on its right, those pointing to it on its left.
pub(super) fn diagram(nodes: &[Node], edges: &[Edge], focus: Option<&str>) -> String {
    if nodes.is_empty() {
        return String::new();
    }
    // Where each table goes: (x, y).
    let mut at: Vec<(f64, f64)> = vec![(0.0, 0.0); nodes.len()];
    let (width, height);
    match focus.and_then(|f| nodes.iter().position(|n| n.name == f)) {
        Some(center) => {
            let name = &nodes[center].name;
            let left: Vec<usize> = (0..nodes.len())
                .filter(|i| *i != center && edges.iter().any(|e| e.to == *name && e.from == nodes[*i].name))
                .collect();
            let right: Vec<usize> = (0..nodes.len())
                .filter(|i| {
                    *i != center && !left.contains(i) && edges.iter().any(|e| e.from == *name && e.to == nodes[*i].name)
                })
                .collect();
            let column = |list: &[usize], x: f64, at: &mut Vec<(f64, f64)>| {
                let mut y = PAD;
                for i in list {
                    at[*i] = (x, y);
                    y += box_h(&nodes[*i]) + GAP_Y;
                }
                y
            };
            let mut x = PAD;
            let mut tallest = PAD + box_h(&nodes[center]);
            if !left.is_empty() {
                tallest = tallest.max(column(&left, x, &mut at));
                x += BOX_W + GAP_X;
            }
            at[center] = (x, PAD);
            x += BOX_W + GAP_X;
            if !right.is_empty() {
                tallest = tallest.max(column(&right, x, &mut at));
                x += BOX_W + GAP_X;
            }
            width = x - GAP_X + PAD;
            height = tallest + PAD;
            let keep: Vec<usize> = left.iter().chain(right.iter()).copied().chain([center]).collect();
            return draw(nodes, edges, &at, &keep, width, height, Some(center));
        }
        None => {
            let ordered = order(nodes, edges);
            let per_row = ((nodes.len() as f64 * 1.4).sqrt().ceil() as usize).clamp(1, 7);
            let mut y = PAD;
            let mut w: f64 = 0.0;
            let degree = |i: usize| edges.iter().filter(|e| e.from == nodes[i].name || e.to == nodes[i].name).count();
            for chunk in ordered.chunks(per_row) {
                // The most linked table of the row in its middle, the others around it.
                let mut by_links: Vec<usize> = chunk.iter().copied().filter(|i| degree(*i) > 0).collect();
                by_links.sort_by_key(|i| std::cmp::Reverse(degree(*i)));
                let mut row: VecDeque<usize> = VecDeque::new();
                for (k, i) in by_links.into_iter().enumerate() {
                    if k % 2 == 0 { row.push_back(i) } else { row.push_front(i) }
                }
                // The tables without a relation after them.
                row.extend(chunk.iter().copied().filter(|i| degree(*i) == 0));
                let mut x = PAD;
                let mut tallest: f64 = 0.0;
                for i in &row {
                    at[*i] = (x, y);
                    x += BOX_W + GAP_X;
                    tallest = tallest.max(box_h(&nodes[*i]));
                }
                w = w.max(x - GAP_X + PAD);
                y += tallest + GAP_Y;
            }
            width = w;
            height = y - GAP_Y + PAD;
        }
    }
    let keep: Vec<usize> = (0..nodes.len()).collect();
    draw(nodes, edges, &at, &keep, width, height, None)
}

fn draw(
    nodes: &[Node],
    edges: &[Edge],
    at: &[(f64, f64)],
    keep: &[usize],
    width: f64,
    height: f64,
    focus: Option<usize>,
) -> String {
    let index = |name: &str| nodes.iter().position(|n| n.name == name).filter(|i| keep.contains(i));
    // The y of a column's row in a table (its middle), or of its head.
    let col_y = |n: usize, col: &str| {
        let (_, y) = at[n];
        match nodes[n].columns.iter().take(MAX_COLS).position(|c| c.0 == col) {
            Some(i) => y + HEAD_H + COL_H * i as f64 + COL_H / 2.0 + 3.0,
            None => y + HEAD_H / 2.0,
        }
    };
    let mut out = format!(
        r#"<svg width="{width:.0}" height="{height:.0}" viewBox="0 0 {width:.0} {height:.0}" role="img" xmlns="http://www.w3.org/2000/svg"><defs><marker id="tip" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="7" markerHeight="7" orient="auto-start-reverse"><path class="tip" d="M0 0L10 5L0 10z"/></marker></defs>"#
    );
    // The relations first, under the tables.
    for e in edges {
        let (Some(a), Some(b)) = (index(&e.from), index(&e.to)) else { continue };
        let (ya, yb) = (col_y(a, &e.from_col), col_y(b, &e.to_col));
        let (xa, xb) = (at[a].0, at[b].0);
        let d = if a == b {
            let x = xa + BOX_W;
            format!("M{x:.1} {ya:.1} C{:.1} {ya:.1} {:.1} {yb:.1} {x:.1} {yb:.1}", x + 46.0, x + 46.0)
        } else if (xb - xa).abs() < 1.0 {
            let x = xa + BOX_W;
            let bend = x + 40.0 + ((ya - yb).abs() / 12.0).min(60.0);
            format!("M{x:.1} {ya:.1} C{bend:.1} {ya:.1} {bend:.1} {yb:.1} {x:.1} {yb:.1}")
        } else if xb > xa {
            let (x1, x2) = (xa + BOX_W, xb);
            let dx = ((x2 - x1) / 2.0).max(30.0);
            format!("M{x1:.1} {ya:.1} C{:.1} {ya:.1} {:.1} {yb:.1} {x2:.1} {yb:.1}", x1 + dx, x2 - dx)
        } else {
            let (x1, x2) = (xa, xb + BOX_W);
            let dx = ((x1 - x2) / 2.0).max(30.0);
            format!("M{x1:.1} {ya:.1} C{:.1} {ya:.1} {:.1} {yb:.1} {x2:.1} {yb:.1}", x1 - dx, x2 + dx)
        };
        let _ = write!(
            out,
            r#"<path class="edge{}" d="{d}" marker-end="url(#tip)"><title>{}.{} → {}.{}</title></path>"#,
            if e.guessed { " guess" } else { "" },
            esc(&e.from),
            esc(&e.from_col),
            esc(&e.to),
            esc(&e.to_col)
        );
    }
    for &i in keep {
        let n = &nodes[i];
        let (x, y) = at[i];
        let h = box_h(n);
        let _ = write!(
            out,
            r#"<a href="{}"{}><rect class="box" x="{x:.1}" y="{y:.1}" width="{BOX_W}" height="{h:.1}" rx="10"/><path class="head" d="M{x:.1} {:.1}a10 10 0 0 1 10-10h{:.1}a10 10 0 0 1 10 10v{:.1}h-{BOX_W}z"/><text class="tn" x="{:.1}" y="{:.1}">{}</text><text class="tr" x="{:.1}" y="{:.1}" text-anchor="end">{}</text><line class="sep" x1="{x:.1}" x2="{:.1}" y1="{:.1}" y2="{:.1}"/>"#,
            esc(&n.href),
            if focus == Some(i) { r#" class="focus""# } else { "" },
            y + 10.0,
            BOX_W - 20.0,
            HEAD_H - 10.0,
            x + 12.0,
            y + 24.0,
            esc(&cut(&n.name, 22)),
            x + BOX_W - 12.0,
            y + 24.0,
            n.rows,
            x + BOX_W,
            y + HEAD_H,
            y + HEAD_H,
        );
        for (j, (name, ty, pk, fk)) in n.columns.iter().take(MAX_COLS).enumerate() {
            let cy = y + HEAD_H + COL_H * j as f64 + COL_H / 2.0 + 7.0;
            let mark = if *pk {
                format!(r#"<circle class="pk" cx="{:.1}" cy="{:.1}" r="3.5"/>"#, x + 14.0, cy - 4.0)
            } else if *fk {
                format!(
                    r#"<rect class="fkm" x="{:.1}" y="{:.1}" width="7" height="7" rx="1.5" transform="rotate(45 {:.1} {:.1})"/>"#,
                    x + 10.5,
                    cy - 7.5,
                    x + 14.0,
                    cy - 4.0
                )
            } else {
                String::new()
            };
            let _ = write!(
                out,
                r#"{mark}<text class="cn" x="{:.1}" y="{cy:.1}">{}</text><text class="ct" x="{:.1}" y="{cy:.1}" text-anchor="end">{}</text>"#,
                x + 24.0,
                esc(&cut(name, 20)),
                x + BOX_W - 10.0,
                esc(&cut(ty, 12)),
            );
        }
        if n.columns.len() > MAX_COLS {
            let cy = y + HEAD_H + COL_H * MAX_COLS as f64 + COL_H / 2.0 + 7.0;
            let _ = write!(
                out,
                r#"<text class="ct" x="{:.1}" y="{cy:.1}">+{}</text>"#,
                x + 24.0,
                n.columns.len() - MAX_COLS
            );
        }
        out.push_str("</a>");
    }
    out.push_str("</svg>");
    out
}

// ---------------------------------------------------------------------------
// Charts
// ---------------------------------------------------------------------------

/// Bars, a line and (for parts of a whole) a ring of `points` (label,
/// value), one shown at a time by a CSS radio switch. `id`: unique in the page.
pub(super) fn charts(id: &str, title: &str, labels: [&str; 3], points: &[(String, f64)]) -> String {
    if points.is_empty() {
        return String::new();
    }
    let max = points.iter().map(|(_, v)| v.abs()).fold(0.0_f64, f64::max);
    if max <= 0.0 {
        return String::new();
    }
    let ring = points.len() <= 12 && points.iter().all(|(_, v)| *v >= 0.0);
    let mut out = format!(
        r#"<div class="viz"><h4>{}</h4><input type="radio" name="{id}" id="{id}-b" class="c-bars" checked><input type="radio" name="{id}" id="{id}-l" class="c-line">{}<div class="tabs3"><label for="{id}-b" class="l-bars">{}</label><label for="{id}-l" class="l-line">{}</label>{}</div>"#,
        esc(title),
        if ring { format!(r#"<input type="radio" name="{id}" id="{id}-r" class="c-ring">"#) } else { String::new() },
        esc(labels[0]),
        esc(labels[1]),
        if ring { format!(r#"<label for="{id}-r" class="l-ring">{}</label>"#, esc(labels[2])) } else { String::new() },
    );
    // Bars.
    out.push_str(r#"<ul class="bars v-bars">"#);
    for (i, (label, v)) in points.iter().enumerate() {
        let _ = write!(
            out,
            r#"<li><span class="label" title="{0}">{0}</span><span class="track"><span style="width:{1:.1}%;background:{2}"></span></span><span class="n">{3}</span></li>"#,
            esc(label),
            v.abs() / max * 100.0,
            PALETTE[i % PALETTE.len()],
            esc(&number(*v)),
        );
    }
    out.push_str("</ul>");
    // A line.
    out.push_str(&line(points, "v-line"));
    // A ring.
    if ring {
        let total: f64 = points.iter().map(|(_, v)| v).sum();
        let r = 60.0_f64;
        let c = 2.0 * std::f64::consts::PI * r;
        let mut acc = 0.0;
        let mut arcs = String::new();
        let mut legend = String::new();
        for (i, (label, v)) in points.iter().enumerate() {
            let part = if total > 0.0 { v / total } else { 0.0 };
            let len = part * c;
            let color = PALETTE[i % PALETTE.len()];
            let _ = write!(
                arcs,
                r#"<circle cx="80" cy="80" r="{r}" fill="none" stroke="{color}" stroke-width="26" stroke-dasharray="{len:.2} {:.2}" stroke-dashoffset="{:.2}" transform="rotate(-90 80 80)"><title>{}: {}</title></circle>"#,
                c - len,
                -acc,
                esc(label),
                esc(&number(*v))
            );
            acc += len;
            let _ = write!(
                legend,
                r#"<li><span class="sw" style="background:{color}"></span><span>{}</span><span class="pc">{:.1} %</span></li>"#,
                esc(label),
                part * 100.0
            );
        }
        let _ = write!(
            out,
            r#"<div class="ring v-ring"><svg viewBox="0 0 160 160" role="img">{arcs}<text x="80" y="86" text-anchor="middle" style="font:700 15px system-ui;fill:var(--fg)">{}</text></svg><ul>{legend}</ul></div>"#,
            esc(&number(total))
        );
    }
    out.push_str("</div>");
    out
}

/// A number as a person reads it: no `.0` on a whole one.
pub(super) fn number(v: f64) -> String {
    if v.fract() == 0.0 && v.abs() < 1e15 { format!("{}", v as i64) } else { format!("{v:.2}") }
}

/// A line over `points`, with its area, its grid, and labels.
fn line(points: &[(String, f64)], class: &str) -> String {
    let (w, h, left, bottom, top) = (640.0_f64, 240.0_f64, 52.0_f64, 34.0_f64, 14.0_f64);
    let max = points.iter().map(|(_, v)| *v).fold(f64::MIN, f64::max).max(0.0);
    let min = points.iter().map(|(_, v)| *v).fold(f64::MAX, f64::min).min(0.0);
    let span = if (max - min).abs() < f64::EPSILON { 1.0 } else { max - min };
    let x = |i: usize| {
        if points.len() == 1 {
            left + (w - left - 16.0) / 2.0
        } else {
            left + (w - left - 16.0) * i as f64 / (points.len() - 1) as f64
        }
    };
    let y = |v: f64| top + (h - top - bottom) * (1.0 - (v - min) / span);
    let mut out = format!(r#"<svg class="line {class}" viewBox="0 0 {w} {h}" role="img">"#);
    for k in 0..=4 {
        let v = min + span * f64::from(k) / 4.0;
        let yy = y(v);
        let _ = write!(
            out,
            r#"<line class="grid" x1="{left}" x2="{:.1}" y1="{yy:.1}" y2="{yy:.1}"/><text x="{:.1}" y="{:.1}" text-anchor="end">{}</text>"#,
            w - 8.0,
            left - 6.0,
            yy + 4.0,
            esc(&number(v))
        );
    }
    let pts: Vec<String> = points.iter().enumerate().map(|(i, (_, v))| format!("{:.1},{:.1}", x(i), y(*v))).collect();
    let base = y(min.max(0.0).min(max));
    let _ = write!(
        out,
        r#"<path class="area" d="M{:.1},{base:.1} L{} L{:.1},{base:.1} Z"/><polyline class="ln" points="{}"/>"#,
        x(0),
        pts.join(" L"),
        x(points.len() - 1),
        pts.join(" ")
    );
    let every = (points.len() / 8).max(1);
    for (i, (label, v)) in points.iter().enumerate() {
        if points.len() <= 40 {
            let _ = write!(
                out,
                r#"<circle cx="{:.1}" cy="{:.1}" r="3.5"><title>{}: {}</title></circle>"#,
                x(i),
                y(*v),
                esc(label),
                esc(&number(*v))
            );
        }
        if i % every == 0 || i + 1 == points.len() {
            let _ = write!(
                out,
                r#"<text x="{:.1}" y="{:.1}" text-anchor="middle">{}</text>"#,
                x(i),
                h - 12.0,
                esc(&cut(label, 10))
            );
        }
    }
    out.push_str("</svg>");
    out
}

/// A histogram: bars of `counts`, labels under the first and the last.
pub(super) fn histogram(counts: &[(String, u64)]) -> String {
    if counts.is_empty() {
        return String::new();
    }
    let (w, h) = (300.0_f64, 96.0_f64);
    let max = counts.iter().map(|(_, n)| *n).max().unwrap_or(1).max(1) as f64;
    let step = w / counts.len() as f64;
    let mut out = format!(r#"<svg class="hist" viewBox="0 0 {w} {:.0}" role="img">"#, h + 16.0);
    for (i, (label, n)) in counts.iter().enumerate() {
        let bh = (*n as f64 / max * (h - 4.0)).max(if *n > 0 { 1.5 } else { 0.0 });
        let _ = write!(
            out,
            r#"<rect x="{:.1}" y="{:.1}" width="{:.1}" height="{bh:.1}" rx="2"><title>{}: {n}</title></rect>"#,
            i as f64 * step + 1.0,
            h - bh,
            (step - 2.0).max(1.0),
            esc(label)
        );
    }
    let first = counts.first().map(|c| c.0.clone()).unwrap_or_default();
    let last = counts.last().map(|c| c.0.clone()).unwrap_or_default();
    let _ = write!(
        out,
        r#"<text x="0" y="{:.0}">{}</text><text x="{w}" y="{:.0}" text-anchor="end">{}</text></svg>"#,
        h + 13.0,
        esc(&cut(&first, 18)),
        h + 13.0,
        esc(&cut(&last, 18))
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(name: &str, cols: &[(&str, bool, bool)]) -> Node {
        Node {
            name: name.into(),
            rows: 3,
            columns: cols.iter().map(|(c, pk, fk)| ((*c).into(), "bigint".into(), *pk, *fk)).collect(),
            href: format!("/t/{name}"),
        }
    }

    #[test]
    fn a_diagram() {
        let nodes = vec![
            node("orders", &[("id", true, false), ("client_id", false, true)]),
            node("clients", &[("id", true, false), ("name", false, false)]),
            node("logs", &[("id", true, false)]),
        ];
        let edges = vec![Edge {
            from: "orders".into(),
            from_col: "client_id".into(),
            to: "clients".into(),
            to_col: "id".into(),
            guessed: true,
        }];
        let all = diagram(&nodes, &edges, None);
        assert!(
            all.starts_with("<svg") && all.contains("orders") && all.contains("logs") && all.contains("edge guess")
        );
        assert_eq!(all.matches("<a href").count(), 3);
        // Focused on clients: orders on its left, logs left out.
        let focused = diagram(&nodes, &edges, Some("clients"));
        assert!(focused.contains("orders") && !focused.contains("logs") && focused.contains(r#"class="focus""#));
        assert_eq!(order(&nodes, &edges)[2], 2, "the table without a relation last");
    }

    #[test]
    fn charts_and_numbers() {
        let points = vec![("a".to_owned(), 3.0), ("b".to_owned(), 1.0)];
        let c = charts("q1", "t", ["Bars", "Line", "Ring"], &points);
        assert!(c.contains("v-bars") && c.contains("v-line") && c.contains("v-ring") && c.contains("75.0 %"));
        let negative = charts("q2", "t", ["Bars", "Line", "Ring"], &[("a".to_owned(), -3.0), ("b".to_owned(), 1.0)]);
        assert!(!negative.contains("v-ring"), "no ring of a negative part");
        assert_eq!(number(2.0), "2");
        assert_eq!(number(2.5), "2.50");
        assert!(histogram(&[("1".into(), 2), ("2".into(), 0)]).contains("<rect"));
        assert_eq!(type_badge("DOUBLE PRECISION"), r#"<span class="ty ty-num">double</span>"#);
    }
}
