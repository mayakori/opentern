//! The direction and actual chart palette at the instant a price alert fires.
use crate::chart::{ChartStyle, style::c32};
use crate::workspaces::LayoutSet;
use egui::{Color32, FontId, TextFormat, text::LayoutJob};
use opentern_core::Timeframe;
use opentern_engine::alerts::{Alert, Condition, Op};
use opentern_series::Rgba;
use serde::{Deserialize, Serialize};
use std::ops::Range;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) enum CrossingInk {
    Up(Rgba),
    Down(Rgba),
}

impl CrossingInk {
    pub fn color(self) -> Rgba {
        match self {
            Self::Up(c) | Self::Down(c) => c,
        }
    }

    pub fn at_fire(a: &Alert, sample: Option<(f64, f64)>, colors: [Rgba; 2]) -> Option<Self> {
        let op = match a.condition {
            Condition::Price { op, .. } | Condition::Line { op, .. } | Condition::Plot { op, .. } => op,
            Condition::Script { .. } | Condition::Move { .. } => return None,
        };
        match op {
            Op::CrossingUp => Some(Self::Up(colors[0])),
            Op::CrossingDown => Some(Self::Down(colors[1])),
            Op::Crossing => {
                let (value, level) = sample?;
                if value > level {
                    Some(Self::Up(colors[0]))
                } else if value < level {
                    Some(Self::Down(colors[1]))
                } else {
                    None
                }
            }
            _ => None,
        }
    }
}

pub(crate) fn saved_charts(layout: &crate::multi::LayoutState) -> impl Iterator<Item = (&str, Timeframe, &ChartStyle)> {
    layout
        .charts
        .get(layout.active)
        .into_iter()
        .chain(
            layout
                .charts
                .iter()
                .enumerate()
                .filter(|(i, _)| *i != layout.active)
                .map(|(_, c)| c),
        )
        .map(|c| (c.symbol.id.as_str(), c.tf, &c.style))
}

/// Prefer the symbol and interval that fired, then its symbol, then the active chart.
pub(crate) fn palette<'a>(
    symbol_id: &str,
    tf: &str,
    charts: impl Iterator<Item = (&'a str, Timeframe, &'a ChartStyle)>,
) -> [Rgba; 2] {
    let mut first = None;
    let mut symbol = None;
    let tf = Timeframe::parse(tf);
    for (id, interval, style) in charts {
        let colors = [style.up_body, style.down_body];
        first.get_or_insert(colors);
        if id == symbol_id {
            if Some(interval) == tf {
                return colors;
            }
            symbol.get_or_insert(colors);
        }
    }
    symbol.or(first).unwrap_or_else(|| {
        let style = ChartStyle::default();
        [style.up_body, style.down_body]
    })
}

pub(crate) fn background_layout(store: &opentern_core::Store) -> Option<LayoutSet> {
    let id = store
        .value("layout_id")
        .and_then(|s| s.parse().ok())
        .or_else(|| store.layouts().first().map(|l| l.id))?;
    LayoutSet::parse(&store.layout_json(id).ok()??)
}

pub(crate) fn background_colors(layout: Option<&LayoutSet>, a: &Alert) -> [Rgba; 2] {
    background_colors_on(layout, a, &a.symbol)
}

pub(crate) fn background_colors_on(layout: Option<&LayoutSet>, a: &Alert, symbol: &str) -> [Rgba; 2] {
    let workspaces = layout.into_iter().flat_map(|l| {
        l.workspaces.get(l.current).into_iter().chain(
            l.workspaces
                .iter()
                .enumerate()
                .filter(move |(i, _)| *i != l.current)
                .map(|(_, ws)| ws),
        )
    });
    palette(symbol, &a.tf, workspaces.flat_map(|ws| saved_charts(&ws.layout)))
}

#[derive(Clone, Debug)]
pub(crate) struct PriceInk {
    pub color: Rgba,
    pub ranges: Vec<Range<usize>>,
}

pub(crate) fn text_job(text: &str, ink: Option<&PriceInk>, font: FontId, base: Color32) -> LayoutJob {
    let normal = TextFormat {
        font_id: font,
        color: base,
        ..Default::default()
    };
    let mut job = LayoutJob::default();
    let mut end = 0;
    if let Some(ink) = ink {
        let accent = TextFormat {
            color: c32(ink.color),
            ..normal.clone()
        };
        for range in &ink.ranges {
            if range.start < end || range.is_empty() {
                continue;
            }
            if let Some(price) = text.get(range.clone()) {
                job.append(&text[end..range.start], 0.0, normal.clone());
                job.append(price, 0.0, accent.clone());
                end = range.end;
            }
        }
    }
    job.append(&text[end..], 0.0, normal);
    job
}
