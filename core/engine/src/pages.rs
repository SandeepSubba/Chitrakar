//! A document's pages, which are its frames at the top of the layers.
//!
//! Where they stand says their order (`pdf::frames_of`), so what puts them in
//! another order, adds one in the middle, or takes one out moves the rest to
//! stand as they stood: in rows, evenly. Only where they do stand so; pages a
//! person has scattered over the page stay where they were put.

use super::{EngineError, Session};
use chitrakar_doc::{Command, Node, NodeId, NodeKind, TextSpec, Transform};

/// One page: which, and its box on the canvas.
#[derive(Clone, Copy, Debug)]
struct Page {
    id: NodeId,
    at: [f32; 2],
    size: [f32; 2],
}

/// How pages stand: how many to a row, how far apart, and from where.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Rows {
    of: usize,
    gap: [f32; 2],
    from: [f32; 2],
    /// Whether they fill the canvas from its corner, which is then theirs:
    /// a frame drawn on a page, and nothing else yet, is no page, and one
    /// pulled wider cut the canvas down to itself.
    fill: bool,
}

/// How far a page may stand from where it would be and stand there still.
const NEAR: f32 = 1.5;

impl Rows {
    /// Where pages of these sizes go.
    fn places(&self, sizes: &[[f32; 2]]) -> Vec<[f32; 2]> {
        let mut out = Vec::with_capacity(sizes.len());
        let ([mut x, mut y], mut tall) = (self.from, 0.0f32);
        for (i, [w, h]) in sizes.iter().enumerate() {
            if i > 0 && i % self.of == 0 {
                x = self.from[0];
                y = (y + tall + self.gap[1]).round();
                tall = 0.0;
            }
            out.push([x, y]);
            x = (x + w + self.gap[0]).round();
            tall = tall.max(*h);
        }
        out
    }
}

/// How far right and down pages reach.
fn reach(at: &[[f32; 2]], sizes: &[[f32; 2]]) -> [f32; 2] {
    at.iter().zip(sizes).fold([0.0f32; 2], |far, (at, size)| {
        [far[0].max(at[0] + size[0]), far[1].max(at[1] + size[1])]
    })
}

/// A name given by the editor and not by a person: `Page 3`, or a copy's.
fn numbered(name: &str) -> bool {
    let name = name.split_once(" copy").map_or(name, |(of, _)| of);
    name.strip_prefix("Page ")
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// What a page's number is called among its layers, by which it is known.
const NUMBER: &str = "Page number";

impl Session {
    /// A page's number, where [`Session::number_pages`] has given it one: the
    /// layer, and how it is set.
    fn number_on(&self, page: NodeId) -> Option<(NodeId, TextSpec)> {
        self.doc.children_of(page).ok()?.iter().find_map(|id| {
            let node = self.doc.node(*id).ok()?;
            match &node.kind {
                NodeKind::Text(spec) if node.name == NUMBER => Some((*id, spec.clone())),
                _ => None,
            }
        })
    }

    /// Every page numbered at its foot, in the order they stand, as part of one
    /// step. Set as the first that has a number is: moved or styled there, all
    /// of them are when it is asked for again. A number goes on being its
    /// page's as pages are added, moved and taken out (`settled`). Whether
    /// anything was changed.
    pub fn number_pages(&mut self) -> Result<bool, EngineError> {
        let pages = self.pages();
        let model = pages.iter().find_map(|p| {
            let (id, spec) = self.number_on(p.id)?;
            Some((p.size, spec, self.doc.node(id).ok()?.transform))
        });
        let mut cmds = Vec::new();
        for (n, page) in pages.iter().enumerate() {
            let [w, h] = page.size;
            let (mut spec, at) = match &model {
                // From the foot as that one is, and across the page if it is.
                Some((of, spec, at)) => {
                    let mut spec = spec.clone();
                    if (spec.width - of[0]).abs() < 0.5 {
                        spec.width = w;
                    }
                    let mut at = *at;
                    at.f += h - of[1];
                    (spec, at)
                }
                None => {
                    let size = (h * 0.018).round().max(8.0);
                    let dark = match &self.doc.node(page.id)?.kind {
                        NodeKind::Artboard {
                            background: Some(c),
                            ..
                        } => {
                            let c = chitrakar_color::to_working(c);
                            c.a > 0.5 && c.g < 0.2
                        }
                        _ => false,
                    };
                    let v = if dark { 1.0 } else { 0.0 };
                    let fill = chitrakar_color::AuthoredColor::Srgb {
                        r: v,
                        g: v,
                        b: v,
                        a: 1.0,
                    };
                    let mut spec = TextSpec::new("1", size, fill);
                    spec.align = chitrakar_doc::TextAlign::Center;
                    spec.width = w;
                    let foot = (h - h * 0.04 - size * 1.2).round();
                    (spec, Transform::translation(0.0, foot))
                }
            };
            spec.text = (n + 1).to_string();
            spec.runs.clear();
            match self.number_on(page.id) {
                Some((id, was)) => {
                    if was != spec {
                        cmds.push(Command::SetKind {
                            id,
                            kind: Box::new(NodeKind::Text(spec)),
                        });
                    }
                    if self.doc.node(id)?.transform != at {
                        cmds.push(Command::SetTransform { id, transform: at });
                    }
                }
                None => {
                    let mut node = Node::text(NUMBER, spec);
                    node.transform = at;
                    cmds.push(Command::AddNode {
                        parent: page.id,
                        index: self.doc.children_of(page.id)?.len(),
                        node: Box::new(node),
                    });
                }
            }
        }
        if cmds.is_empty() {
            return Ok(false);
        }
        self.apply_labeled(Command::Batch(cmds), Some("Number the pages".into()))?;
        Ok(true)
    }

    /// Whether the frames at the top are the document's pages. On a page with
    /// other things, covering little of it, they are photographs cropped by
    /// them: a flyer's second side came out the size of its picture.
    pub fn frames_are_pages(&self) -> bool {
        let kids = self.doc.children_of(self.doc.root()).unwrap_or(&[]);
        let shown = || kids.iter().filter_map(|id| self.doc.node(*id).ok());
        let covered: f32 = shown()
            .map(|n| match &n.kind {
                NodeKind::Artboard { width, height, .. } => width * height,
                _ => 0.0,
            })
            .sum();
        let page = self.doc.meta.width as f32 * self.doc.meta.height as f32;
        covered >= 0.5 * page
            || !shown().any(|n| {
                n.visible
                    && !matches!(
                        n.kind,
                        NodeKind::Artboard { .. } | NodeKind::Adjustment(_) | NodeKind::Filter(_)
                    )
            })
    }

    /// The document's pages in their order; none where its frames are no
    /// pages.
    fn pages(&self) -> Vec<Page> {
        if !self.frames_are_pages() {
            return Vec::new();
        }
        let kids = self.doc.children_of(self.doc.root()).unwrap_or(&[]);
        let mut left: Vec<Page> = kids
            .iter()
            .filter(|id| {
                self.doc
                    .node(**id)
                    .is_ok_and(|n| matches!(n.kind, NodeKind::Artboard { .. }))
            })
            .filter_map(|id| {
                let [x, y, w, h] = self.bounds_of(*id)?;
                Some(Page {
                    id: *id,
                    at: [x, y],
                    size: [w, h],
                })
            })
            .collect();
        // Along each row and the rows down, as an export has them.
        left.sort_by(|a, b| a.at[1].total_cmp(&b.at[1]));
        let mut out = Vec::with_capacity(left.len());
        while let Some(first) = left.first().copied() {
            let level = |p: &Page| {
                let shared = (p.at[1] + p.size[1]).min(first.at[1] + first.size[1])
                    - p.at[1].max(first.at[1]);
                shared >= 0.5 * p.size[1].min(first.size[1])
            };
            let (mut row, rest): (Vec<_>, Vec<_>) = left.into_iter().partition(level);
            row.sort_by(|a, b| a.at[0].total_cmp(&b.at[0]));
            out.extend(row);
            left = rest;
        }
        out
    }

    /// The pages' ids, in their order.
    pub fn pages_in_order(&self) -> Vec<NodeId> {
        self.pages().iter().map(|p| p.id).collect()
    }

    /// How these pages stand, taken from the first of them, and whether all
    /// of them stand so.
    fn rows_of(&self, pages: &[Page]) -> (Rows, bool) {
        let first = pages.first().copied();
        let from = first.map_or([0.0; 2], |p| p.at);
        let size = first.map_or([0.0; 2], |p| p.size);
        let usual = (size[0] * 0.05).round().max(20.0);
        let level = |p: &&Page| (p.at[1] - from[1]).abs() <= NEAR;
        let row = pages.iter().take_while(level).count().max(1);
        let space = |a: f32| {
            if (0.0..=4.0 * usual).contains(&a) {
                a
            } else {
                usual
            }
        };
        let across = match pages.get(1) {
            Some(p) if row > 1 => space(p.at[0] - from[0] - size[0]),
            _ => usual,
        };
        let down = pages.get(row).map_or(usual, |p| {
            let tall = pages[..row].iter().fold(0.0f32, |t, p| t.max(p.size[1]));
            space(p.at[1] - from[1] - tall)
        });
        let sizes: Vec<_> = pages.iter().map(|p| p.size).collect();
        let far = reach(&pages.iter().map(|p| p.at).collect::<Vec<_>>(), &sizes);
        let canvas = [self.doc.meta.width as f32, self.doc.meta.height as f32];
        let rows = Rows {
            of: if row == pages.len() { usize::MAX } else { row },
            gap: [across, down],
            from,
            fill: from.iter().all(|v| v.abs() <= NEAR)
                && far.iter().zip(canvas).all(|(f, c)| (f - c).abs() <= NEAR),
        };
        let even = rows
            .places(&sizes)
            .iter()
            .zip(pages)
            .all(|(at, p)| (at[0] - p.at[0]).abs() <= NEAR && (at[1] - p.at[1]).abs() <= NEAR);
        (rows, even)
    }

    /// The pages in their order, where they stand in even rows and fill the
    /// canvas: what is given back to [`Session::settle_pages`] once one has been changed.
    pub fn pages_laid(&self) -> Vec<NodeId> {
        let pages = self.pages();
        let (rows, even) = self.rows_of(&pages);
        if pages.is_empty() || !even || !rows.fill {
            return Vec::new();
        }
        self.pages_stood.set(Some(rows));
        pages.iter().map(|p| p.id).collect()
    }

    /// Have the pages stand in this order, in rows as they did, the canvas
    /// holding them all and those only numbered numbered by it; as part of the
    /// last step. Whether anything was changed.
    pub fn settle_pages(&mut self, order: &[NodeId]) -> Result<bool, EngineError> {
        // (As they stood when they were asked for: with one made larger since,
        // it lies over the next.)
        let rows = match self.pages_stood.take() {
            Some(rows) => rows,
            None => self.rows_of(&self.pages()).0,
        };
        let Some(cmd) = self.settled(order, rows)? else {
            return Ok(false);
        };
        self.apply(cmd)?;
        self.merge_last();
        Ok(true)
    }

    fn settled(&self, order: &[NodeId], rows: Rows) -> Result<Option<Command>, EngineError> {
        let root = self.doc.root();
        let kids = self.doc.children_of(root)?.to_vec();
        let pages: Vec<Page> = order
            .iter()
            .filter(|id| kids.contains(id))
            .filter_map(|id| {
                let [x, y, w, h] = self.bounds_of(*id)?;
                Some(Page {
                    id: *id,
                    at: [x, y],
                    size: [w, h],
                })
            })
            .collect();
        if pages.is_empty() {
            return Ok(None);
        }
        let sizes: Vec<_> = pages.iter().map(|p| p.size).collect();
        let (pw, ph) = (self.doc.meta.width, self.doc.meta.height);
        let canvas = |at: &[[f32; 2]]| {
            let far = reach(at, &sizes);
            let whole = |v: f32| v.max(1.0).ceil().min(u32::MAX as f32) as u32;
            (whole(far[0]), whole(far[1]))
        };
        // In fewer to a row where a row would be too long to hold.
        let mut of = rows.of.min(pages.len());
        let (at, size) = loop {
            let at = Rows { of, ..rows }.places(&sizes);
            let size = canvas(&at);
            if chitrakar_doc::canvas_fits(size.0, size.1) {
                break (at, size);
            }
            of -= 1;
            if of == 0 {
                return Err(EngineError::BadCommand(
                    "one page more would be past what a document can hold: make the pages smaller (Image \u{203a} Image size), or begin another document for the rest".into(),
                ));
            }
        };
        let mut cmds = Vec::new();
        for (n, (page, to)) in pages.iter().zip(&at).enumerate() {
            let node = self.doc.node(page.id)?;
            let (dx, dy) = (to[0] - page.at[0], to[1] - page.at[1]);
            if dx.abs() > 1e-3 || dy.abs() > 1e-3 {
                cmds.push(Command::SetTransform {
                    id: page.id,
                    transform: Transform::translation(dx, dy).compose(node.transform),
                });
            }
            let name = format!("Page {}", n + 1);
            if numbered(&node.name) && node.name != name {
                cmds.push(Command::SetName { id: page.id, name });
            }
            // And its number at the foot, unless something else has been
            // written there.
            if let Some((id, mut spec)) = self.number_on(page.id) {
                let number = (n + 1).to_string();
                if spec.text != number && spec.text.parse::<u32>().is_ok() {
                    spec.text = number;
                    spec.runs.clear();
                    cmds.push(Command::SetKind {
                        id,
                        kind: Box::new(NodeKind::Text(spec)),
                    });
                }
            }
        }
        // And one over another in the layers as they come, so that a page's
        // row carried past another's says the same as this.
        let mut slots = pages.iter();
        let want: Vec<NodeId> = kids
            .iter()
            .map(|id| match pages.iter().any(|p| p.id == *id) {
                true => slots.next().map_or(*id, |p| p.id),
                false => *id,
            })
            .collect();
        let mut now = kids;
        for (index, id) in want.iter().enumerate() {
            if now[index] == *id {
                continue;
            }
            let Some(was) = now.iter().position(|n| n == id) else {
                continue;
            };
            now.remove(was);
            now.insert(index, *id);
            cmds.push(Command::MoveNode {
                id: *id,
                parent: root,
                index,
            });
        }
        // The canvas is theirs where they are all there is on it.
        let alone = now.len() == pages.len() && rows.fill;
        let size = match alone {
            true => size,
            false => (size.0.max(pw), size.1.max(ph)),
        };
        if size != (pw, ph) {
            cmds.push(Command::ResizeCanvas {
                width: size.0,
                height: size.1,
                dx: 0.0,
                dy: 0.0,
            });
        }
        Ok((!cmds.is_empty()).then_some(Command::Batch(cmds)))
    }

    /// The page a layer is, or is on.
    fn page_of(&self, id: NodeId) -> Option<NodeId> {
        let pages = self.pages_in_order();
        let mut at = Some(id);
        while let Some(id) = at {
            if pages.contains(&id) {
                return Some(id);
            }
            at = self.doc.parent_of(id);
        }
        None
    }

    /// `steps` of the history made one, said as `label`.
    fn as_one(&mut self, steps: usize, label: &str) {
        for _ in 1..steps {
            self.merge_last();
        }
        if let Some(last) = self.undo.last_mut() {
            last.label = label.into();
        }
    }

    /// One more page, of the size and ground of the one picked (`after`: a
    /// page or anything on one) or else the last, and after it: the other side
    /// of a card, the next of a leaflet. A document with no pages has what is
    /// on it put into the first. One step; the answer is the new page.
    pub fn add_page(&mut self, after: Option<NodeId>) -> Result<NodeId, EngineError> {
        let after = after.and_then(|id| self.page_of(id));
        let pages = self.pages();
        let mut steps = 0;
        if pages.is_empty() {
            self.first_page()?;
            steps += 1;
        }
        let made = self.page_after(after);
        match made {
            Ok((id, more)) => {
                self.as_one(steps + more, "Add a page");
                Ok(id)
            }
            Err(e) => {
                for _ in 0..steps {
                    self.take_back()?;
                }
                Err(e)
            }
        }
    }

    /// What is on the page put into a frame of its size.
    fn first_page(&mut self) -> Result<(), EngineError> {
        let root = self.doc.root();
        let kids = self.doc.children_of(root)?.to_vec();
        let first = self.doc.peek_next_id();
        let white = chitrakar_color::AuthoredColor::Srgb {
            r: 1.0,
            g: 1.0,
            b: 1.0,
            a: 1.0,
        };
        let (w, h) = (self.doc.meta.width as f32, self.doc.meta.height as f32);
        let mut cmds = vec![Command::AddNode {
            parent: root,
            index: 0,
            node: Box::new(Node::artboard("Page 1", w, h, Some(white))),
        }];
        cmds.extend(
            kids.iter()
                .enumerate()
                .map(|(index, id)| Command::MoveNode {
                    id: *id,
                    parent: first,
                    index,
                }),
        );
        self.apply(Command::Batch(cmds))
    }

    /// A page like the one it goes after, and how many steps that was.
    fn page_after(&mut self, after: Option<NodeId>) -> Result<(NodeId, usize), EngineError> {
        let pages = self.pages();
        let (rows, even) = self.rows_of(&pages);
        let at = after
            .and_then(|id| pages.iter().position(|p| p.id == id))
            .or(pages.len().checked_sub(1))
            .ok_or_else(|| EngineError::BadCommand("there is no page".into()))?;
        let like = pages[at];
        let ground = match &self.doc.node(like.id)?.kind {
            NodeKind::Artboard { background, .. } => background.clone(),
            _ => None,
        };
        let [w, h] = like.size.map(f32::round);
        let mut node = Node::artboard("Page 0", w, h, ground);
        node.transform = Transform::translation(like.at[0], like.at[1]);
        let root = self.doc.root();
        let index = self
            .doc
            .children_of(root)?
            .iter()
            .position(|c| *c == like.id)
            .map_or(0, |i| i + 1);
        self.apply(Command::AddNode {
            parent: root,
            index,
            node: Box::new(node),
        })?;
        let new = self.doc.children_of(root)?[index];
        // Numbered as the page it is like is.
        if let Some((id, _)) = self.number_on(like.id) {
            let node = Box::new(self.doc.node(id)?.clone());
            self.apply(Command::AddNode {
                parent: new,
                index: 0,
                node,
            })?;
            self.merge_last();
        }
        let more = self.stand_after(&pages, rows, even, at, &[new])?;
        Ok((new, 1 + more))
    }

    /// New pages stood after the one at `at`: how many steps that was, one or
    /// none. The last step is taken back where there is no room.
    fn stand_after(
        &mut self,
        pages: &[Page],
        rows: Rows,
        even: bool,
        at: usize,
        new: &[NodeId],
    ) -> Result<usize, EngineError> {
        let mut order: Vec<NodeId> = pages.iter().map(|p| p.id).collect();
        let cmd = if even {
            order.splice(at + 1..at + 1, new.iter().copied());
            self.settled(&order, rows)
        } else {
            self.stood_beside(pages, rows, new)
        };
        let done = cmd.and_then(|cmd| match cmd {
            Some(cmd) => self.apply(cmd).map(|_| 1),
            None => Ok(0),
        });
        if done.is_err() {
            self.take_back()?;
        }
        done
    }

    /// New pages where the others stand anyhow: to the right of them all.
    fn stood_beside(
        &self,
        pages: &[Page],
        rows: Rows,
        new: &[NodeId],
    ) -> Result<Option<Command>, EngineError> {
        let far = pages.iter().map(|p| p.at[0] + p.size[0]);
        let mut x = far.fold(0.0f32, f32::max) + rows.gap[0];
        let (mut w, mut h) = (self.doc.meta.width, self.doc.meta.height);
        let mut cmds = Vec::new();
        let mut taken: Vec<String> = Vec::new();
        for id in new {
            let node = self.doc.node(*id)?;
            let [bx, by, bw, bh] = self.bounds_of(*id).unwrap_or_default();
            cmds.push(Command::SetTransform {
                id: *id,
                transform: Transform::translation(x.round() - bx, rows.from[1] - by)
                    .compose(node.transform),
            });
            if numbered(&node.name) {
                let used = |name: &String| {
                    taken.contains(name)
                        || self
                            .doc
                            .nodes()
                            .any(|(other, n)| other != id && n.name == *name)
                };
                let name = (1..).map(|n| format!("Page {n}")).find(|name| !used(name));
                if let Some(name) = name {
                    taken.push(name.clone());
                    cmds.push(Command::SetName { id: *id, name });
                }
            }
            w = w.max((x.round() + bw).ceil() as u32);
            h = h.max((rows.from[1] + bh).ceil() as u32);
            x += bw + rows.gap[0];
        }
        if !chitrakar_doc::canvas_fits(w, h) {
            return Err(EngineError::BadCommand(
                "there is no room beside the pages for one more: move them closer together, or begin another document for the rest".into(),
            ));
        }
        cmds.push(Command::ResizeCanvas {
            width: w,
            height: h,
            dx: 0.0,
            dy: 0.0,
        });
        Ok(Some(Command::Batch(cmds)))
    }

    /// Pages made again, after the last of them; `None` where one of them is
    /// no page, and they are copied as any layers are. Laid over the first by
    /// a nudge, a page's copy hid it.
    pub fn copy_pages(&mut self, ids: &[NodeId]) -> Result<Option<Vec<NodeId>>, EngineError> {
        let pages = self.pages();
        let place = |id: &NodeId| pages.iter().position(|p| p.id == *id);
        let mut at: Vec<usize> = ids.iter().filter_map(place).collect();
        if at.len() != ids.len() || at.is_empty() {
            return Ok(None);
        }
        at.sort_unstable();
        at.dedup();
        let (rows, even) = self.rows_of(&pages);
        let asked: Vec<NodeId> = at.iter().map(|i| pages[*i].id).collect();
        let copies = self.duplicate_nodes(&asked, false)?;
        let more = self.stand_after(&pages, rows, even, at[at.len() - 1], &copies)?;
        self.as_one(
            1 + more,
            if copies.len() == 1 {
                "Duplicate page"
            } else {
                "Duplicate pages"
            },
        );
        Ok(Some(copies))
    }

    /// Layers just pasted that are pages all of them, stood after the page
    /// picked (or the last) as part of the step that pasted them. Whether they
    /// were.
    pub fn place_pages(
        &mut self,
        new: &[NodeId],
        after: Option<NodeId>,
    ) -> Result<bool, EngineError> {
        let root = self.doc.root();
        let all = new.iter().all(|id| {
            self.doc.parent_of(*id) == Some(root)
                && self
                    .doc
                    .node(*id)
                    .is_ok_and(|n| matches!(n.kind, NodeKind::Artboard { .. }))
        });
        if new.is_empty() || !all {
            return Ok(false);
        }
        let after = after.and_then(|id| self.page_of(id));
        let mut pages = self.pages();
        pages.retain(|p| !new.contains(&p.id));
        if pages.is_empty() {
            return Ok(false);
        }
        let (rows, even) = self.rows_of(&pages);
        let at = after
            .and_then(|id| pages.iter().position(|p| p.id == id))
            .unwrap_or(pages.len() - 1);
        if self.stand_after(&pages, rows, even, at, new)? > 0 {
            self.merge_last();
        }
        Ok(true)
    }

    /// One page of several cut down to a part of it, given from its corner:
    /// what is on it stays where it is on it, and the pages after it close up.
    pub fn crop_page(
        &mut self,
        id: NodeId,
        [dx, dy]: [f32; 2],
        size: [f32; 2],
    ) -> Result<(), EngineError> {
        let laid = self.pages_laid();
        let node = self.doc.node(id)?;
        let NodeKind::Artboard {
            background,
            export_scale,
            ..
        } = node.kind.clone()
        else {
            return Err(EngineError::BadCommand("that is no page".into()));
        };
        let [width, height] = size.map(|v| v.max(1.0));
        let kind = Box::new(NodeKind::Artboard {
            width,
            height,
            background,
            export_scale,
        });
        let transform = node.transform.compose(Transform::translation(dx, dy));
        let mut cmds = vec![
            Command::SetKind { id, kind },
            Command::SetTransform { id, transform },
        ];
        for on in self.doc.children_of(id)? {
            let node = self.doc.node(*on)?;
            let transform = Transform::translation(-dx, -dy).compose(node.transform);
            cmds.push(Command::SetTransform { id: *on, transform });
            // (A mask is written in the page's space, as a layer's place is.)
            if let Some(mask) = &node.mask {
                let mask = Self::carried_into(mask, Transform::translation(dx, dy));
                cmds.push(Command::SetMask {
                    id: *on,
                    mask: mask.map(Box::new),
                });
            }
        }
        let label = format!("Crop to {width} \u{d7} {height}");
        self.apply_labeled(Command::Batch(cmds), Some(label))?;
        if laid.contains(&id) {
            self.settle_pages(&laid)?;
        }
        Ok(())
    }

    /// The page a layer is or is on, one place earlier or later among them.
    /// Whether there was one there to change with.
    pub fn move_page(&mut self, id: NodeId, later: bool) -> Result<bool, EngineError> {
        let pages = self.pages();
        let Some(at) = self
            .page_of(id)
            .and_then(|id| pages.iter().position(|p| p.id == id))
        else {
            return Ok(false);
        };
        let to = if later { at + 1 } else { at.wrapping_sub(1) };
        if to >= pages.len() {
            return Ok(false);
        }
        let mut order: Vec<NodeId> = pages.iter().map(|p| p.id).collect();
        order.swap(at, to);
        let (rows, even) = self.rows_of(&pages);
        // (Scattered, the two change places, and the rest stay.)
        let cmd = if even {
            self.settled(&order, rows)?
        } else {
            let (a, b) = (pages[at], pages[to]);
            let mut cmds = Vec::new();
            for (page, place) in [(a, b.at), (b, a.at)] {
                let by = Transform::translation(place[0] - page.at[0], place[1] - page.at[1]);
                cmds.push(Command::SetTransform {
                    id: page.id,
                    transform: by.compose(self.doc.node(page.id)?.transform),
                });
            }
            Some(Command::Batch(cmds))
        };
        let Some(cmd) = cmd else {
            return Ok(false);
        };
        let label = if later {
            "Move page later"
        } else {
            "Move page earlier"
        };
        self.apply_labeled(cmd, Some(label.into()))?;
        Ok(true)
    }

    /// Delete layers, and where pages are among them have the rest close up:
    /// one taken out of the middle left a hole that looked like a blank page.
    pub fn delete_layers(&mut self, ids: &[NodeId]) -> Result<(), EngineError> {
        let laid = self.pages_laid();
        let rows = self.rows_of(&self.pages()).0;
        self.delete_only(ids)?;
        if laid.len() > 1 && laid.iter().any(|p| ids.contains(p)) {
            if let Some(cmd) = self.settled(&laid, rows)? {
                self.apply(cmd)?;
                self.merge_last();
            }
        }
        Ok(())
    }

    /// The pages stood as their rows among the layers now are, the lowest
    /// first, where `was` (from [`Session::pages_laid`]) is how they stood
    /// before: a page's row carried past another's, or the page raised, puts
    /// it there among the pages. Part of the last step.
    pub fn settle_rows(&mut self, was: &[NodeId]) -> Result<bool, EngineError> {
        let kids = self.doc.children_of(self.doc.root())?;
        let order: Vec<NodeId> = kids.iter().copied().filter(|id| was.contains(id)).collect();
        if order.len() != was.len() || order == was {
            return Ok(false);
        }
        self.settle_pages(&order)
    }
}
