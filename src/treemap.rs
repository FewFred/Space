// ---------- Treemap (rectangles normalisés 0..1) ----------

#[derive(Clone, Copy)]
pub struct NRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

pub struct Cell {
    pub rect: NRect,
    pub node: usize,
}

pub fn layout_treemap(unit: NRect, mut items: Vec<(usize, u64)>, out: &mut Vec<Cell>) {
    items.retain(|&(_, s)| s > 0);
    items.sort_unstable_by_key(|item| std::cmp::Reverse(item.1));
    layout_slice(unit, &items, out);
}

fn layout_slice(unit: NRect, items: &[(usize, u64)], out: &mut Vec<Cell>) {
    if items.is_empty() || unit.w <= 0.0 || unit.h <= 0.0 {
        return;
    }
    if items.len() == 1 {
        out.push(Cell {
            rect: unit,
            node: items[0].0,
        });
        return;
    }
    let total: u64 = items.iter().map(|&(_, s)| s).sum();
    if total == 0 {
        return;
    }
    let mut acc: u64 = 0;
    let mut split = 1usize;
    for (i, &(_, s)) in items.iter().enumerate() {
        acc += s;
        if acc * 2 >= total {
            split = i + 1;
            break;
        }
    }
    split = split.clamp(1, items.len() - 1);
    let (left, right) = items.split_at(split);
    let frac = left.iter().map(|&(_, s)| s).sum::<u64>() as f32 / total as f32;
    if unit.w >= unit.h {
        let w = unit.w * frac;
        layout_slice(
            NRect {
                x: unit.x,
                y: unit.y,
                w,
                h: unit.h,
            },
            left,
            out,
        );
        layout_slice(
            NRect {
                x: unit.x + w,
                y: unit.y,
                w: unit.w - w,
                h: unit.h,
            },
            right,
            out,
        );
    } else {
        let h = unit.h * frac;
        layout_slice(
            NRect {
                x: unit.x,
                y: unit.y,
                w: unit.w,
                h,
            },
            left,
            out,
        );
        layout_slice(
            NRect {
                x: unit.x,
                y: unit.y + h,
                w: unit.w,
                h: unit.h - h,
            },
            right,
            out,
        );
    }
}
