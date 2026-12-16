//! Merging V8 script coverage of the same script, with the semantics of
//! `@bcoe/v8-coverage` 1.0 `mergeScriptCovs` (what `@vitest/coverage-v8`
//! uses to add up the coverage of one module across test files).
//!
//! Functions match by their root range; block coverage wins over function
//! coverage; matched functions merge as range trees whose counts add up, and
//! the result is normalized (sorted, adjacent equal ranges joined, ranges equal
//! to their parent folded in).

use rustc_hash::FxHashMap;

use crate::{V8CoverageRange, V8FunctionCoverage};

/// `mergeScriptCovs` of the given function lists of one script, in order.
/// One list is normalized; none gives an empty list.
pub fn merge_script_functions(scripts: &[&[V8FunctionCoverage]]) -> Vec<V8FunctionCoverage> {
    match scripts {
        [] => Vec::new(),
        [single] => {
            let mut functions: Vec<V8FunctionCoverage> =
                single.iter().cloned().map(normalize_function).collect();
            functions.sort_by(compare_functions);
            functions
        }
        _ => {
            let mut order: Vec<String> = Vec::new();
            let mut by_root: FxHashMap<String, Vec<&V8FunctionCoverage>> = FxHashMap::default();
            for script in scripts {
                for function in *script {
                    let Some(root) = function.ranges.first() else { continue };
                    let key = format!("{};{}", root.start_offset, root.end_offset);
                    match by_root.get_mut(&key) {
                        None => {
                            order.push(key.clone());
                            by_root.insert(key, vec![function]);
                        }
                        Some(list) if !list[0].is_block_coverage && function.is_block_coverage => {
                            *list = vec![function];
                        }
                        Some(list) if list[0].is_block_coverage && !function.is_block_coverage => {}
                        Some(list) => list.push(function),
                    }
                }
            }
            let mut functions: Vec<V8FunctionCoverage> =
                order.iter().map(|key| merge_functions(&by_root[key])).collect();
            functions.sort_by(compare_functions);
            functions
        }
    }
}

fn compare_ranges(a: &V8CoverageRange, b: &V8CoverageRange) -> std::cmp::Ordering {
    a.start_offset.cmp(&b.start_offset).then(b.end_offset.cmp(&a.end_offset))
}

fn compare_functions(a: &V8FunctionCoverage, b: &V8FunctionCoverage) -> std::cmp::Ordering {
    match (a.ranges.first(), b.ranges.first()) {
        (Some(a), Some(b)) => compare_ranges(a, b),
        _ => std::cmp::Ordering::Equal,
    }
}

fn normalize_function(mut function: V8FunctionCoverage) -> V8FunctionCoverage {
    function.ranges.sort_by(compare_ranges);
    let mut arena = Arena::default();
    if let Some(root) = arena.build_from_sorted_ranges(&function.ranges) {
        arena.normalize(root);
        function.ranges = arena.to_ranges(root);
    }
    function
}

fn merge_functions(functions: &[&V8FunctionCoverage]) -> V8FunctionCoverage {
    if let [single] = functions {
        return normalize_function((*single).clone());
    }
    let mut arena = Arena::default();
    let trees: Vec<usize> = functions
        .iter()
        .filter_map(|function| arena.build_from_sorted_ranges(&function.ranges))
        .collect();
    let root = arena.merge_trees(&trees).expect("at least two functions");
    arena.normalize(root);
    let ranges = arena.to_ranges(root);
    let is_block_coverage = !(ranges.len() == 1 && ranges[0].count == 0);
    V8FunctionCoverage {
        function_name: functions[0].function_name.clone(),
        ranges,
        is_block_coverage,
    }
}

#[derive(Debug, Clone)]
struct Tree {
    start: u32,
    end: u32,
    delta: i64,
    children: Vec<usize>,
}

#[derive(Default)]
struct Arena {
    trees: Vec<Tree>,
}

impl Arena {
    fn add(&mut self, start: u32, end: u32, delta: i64, children: Vec<usize>) -> usize {
        self.trees.push(Tree { start, end, delta, children });
        self.trees.len() - 1
    }

    /// `RangeTree.fromSortedRanges`.
    fn build_from_sorted_ranges(&mut self, ranges: &[V8CoverageRange]) -> Option<usize> {
        let mut root = None;
        let mut stack: Vec<(usize, i64)> = Vec::new();
        for range in ranges {
            let count = i64::from(range.count);
            let node = self.add(range.start_offset, range.end_offset, count, Vec::new());
            if root.is_none() {
                root = Some(node);
                stack.push((node, count));
                continue;
            }
            let (mut parent, mut parent_count);
            loop {
                (parent, parent_count) = *stack.last().expect("stack holds the open ranges");
                if range.start_offset < self.trees[parent].end {
                    break;
                }
                stack.pop();
                if stack.is_empty() {
                    break;
                }
            }
            self.trees[node].delta -= parent_count;
            self.trees[parent].children.push(node);
            stack.push((node, count));
        }
        root
    }

    /// `RangeTree.prototype.normalize`.
    fn normalize(&mut self, id: usize) {
        let children = std::mem::take(&mut self.trees[id].children);
        let mut normalized: Vec<usize> = Vec::new();
        let mut head: Option<usize> = None;
        let mut tail: Vec<usize> = Vec::new();
        let mut current_end = 0u32;
        let mut has_end = false;
        for child in children {
            match head {
                None => head = Some(child),
                Some(h)
                    if self.trees[child].delta == self.trees[h].delta
                        && has_end
                        && self.trees[child].start == current_end =>
                {
                    tail.push(child);
                }
                Some(h) => {
                    self.end_chain(h, &mut tail, &mut normalized);
                    head = Some(child);
                }
            }
            current_end = self.trees[child].end;
            has_end = true;
        }
        if let Some(h) = head {
            self.end_chain(h, &mut tail, &mut normalized);
        }
        if let [only] = normalized[..] {
            let (start, end) = (self.trees[id].start, self.trees[id].end);
            if self.trees[only].start == start && self.trees[only].end == end {
                self.trees[id].delta += self.trees[only].delta;
                self.trees[id].children = std::mem::take(&mut self.trees[only].children);
                return;
            }
        }
        self.trees[id].children = normalized;
    }

    fn end_chain(&mut self, head: usize, tail: &mut Vec<usize>, normalized: &mut Vec<usize>) {
        if let Some(&last) = tail.last() {
            self.trees[head].end = self.trees[last].end;
            for tail_tree in tail.drain(..) {
                let shift = self.trees[tail_tree].delta - self.trees[head].delta;
                let sub_children = std::mem::take(&mut self.trees[tail_tree].children);
                for sub_child in sub_children {
                    self.trees[sub_child].delta += shift;
                    self.trees[head].children.push(sub_child);
                }
            }
        }
        self.normalize(head);
        normalized.push(head);
    }

    /// `RangeTree.prototype.split`: keeps `[start, value)` in `id` and returns
    /// `[value, end)`.
    fn split(&mut self, id: usize, value: u32) -> usize {
        let children = self.trees[id].children.clone();
        let mut left_len = children.len();
        let mut mid = None;
        for (index, &child) in children.iter().enumerate() {
            let (start, end) = (self.trees[child].start, self.trees[child].end);
            if start < value && value < end {
                mid = Some(self.split(child, value));
                left_len = index + 1;
                break;
            } else if start >= value {
                left_len = index;
                break;
            }
        }
        let mut right: Vec<usize> = self.trees[id].children.split_off(left_len);
        if let Some(mid) = mid {
            right.insert(0, mid);
        }
        let (end, delta) = (self.trees[id].end, self.trees[id].delta);
        let result = self.add(value, end, delta, right);
        self.trees[id].end = value;
        result
    }

    fn to_ranges(&self, root: usize) -> Vec<V8CoverageRange> {
        let mut ranges = Vec::new();
        let mut stack = vec![(root, 0i64)];
        while let Some((id, parent_count)) = stack.pop() {
            let tree = &self.trees[id];
            let count = parent_count + tree.delta;
            ranges.push(V8CoverageRange {
                start_offset: tree.start,
                end_offset: tree.end,
                count: u32::try_from(count.max(0)).unwrap_or(u32::MAX),
            });
            for &child in tree.children.iter().rev() {
                stack.push((child, count));
            }
        }
        ranges
    }

    /// `mergeRangeTrees`.
    fn merge_trees(&mut self, trees: &[usize]) -> Option<usize> {
        match trees {
            [] => None,
            [single] => Some(*single),
            _ => {
                let first = trees[0];
                let delta = trees.iter().map(|&tree| self.trees[tree].delta).sum();
                let children = self.merge_children(trees);
                let (start, end) = (self.trees[first].start, self.trees[first].end);
                Some(self.add(start, end, delta, children))
            }
        }
    }

    /// `mergeRangeTreeChildren`.
    fn merge_children(&mut self, parents: &[usize]) -> Vec<usize> {
        let mut result = Vec::new();
        let mut queue = StartQueue::new(self, parents);
        let mut nested = Nested::default();
        let mut open: Option<(u32, u32)> = None;
        while let Some((offset, events)) = queue.next() {
            if let Some((start, end)) = open
                && end <= offset
            {
                result.push(self.next_child(start, end, &mut nested));
                open = None;
            }
            match open {
                None => {
                    let mut open_end = offset + 1;
                    for (parent, tree) in events {
                        open_end = open_end.max(self.trees[tree].end);
                        nested.insert(parent, tree);
                    }
                    queue.pending_offset = open_end;
                    open = Some((offset, open_end));
                }
                Some((_, end)) => {
                    for (parent, tree) in events {
                        if self.trees[tree].end > end {
                            let right = self.split(tree, end);
                            queue.pending.get_or_insert_with(Vec::new).push((parent, right));
                        }
                        nested.insert(parent, tree);
                    }
                }
            }
        }
        if let Some((start, end)) = open {
            result.push(self.next_child(start, end, &mut nested));
        }
        result
    }

    fn next_child(&mut self, start: u32, end: u32, nested: &mut Nested) -> usize {
        let groups = std::mem::take(&mut nested.groups);
        nested.order.clear();
        let mut matching = Vec::new();
        for trees in groups {
            if let [only] = trees[..]
                && self.trees[only].start == start
                && self.trees[only].end == end
            {
                matching.push(only);
            } else {
                matching.push(self.add(start, end, 0, trees));
            }
        }
        self.merge_trees(&matching).expect("an open range has trees")
    }
}

/// `parentToNested`: trees per parent index, in first-insertion order.
#[derive(Default)]
struct Nested {
    order: FxHashMap<usize, usize>,
    groups: Vec<Vec<usize>>,
}

impl Nested {
    fn insert(&mut self, parent: usize, tree: usize) {
        let slot = *self.order.entry(parent).or_insert_with(|| {
            self.groups.push(Vec::new());
            self.groups.len() - 1
        });
        self.groups[slot].push(tree);
    }
}

/// `StartEventQueue`.
struct StartQueue {
    queue: Vec<(u32, Vec<(usize, usize)>)>,
    next_index: usize,
    pending_offset: u32,
    pending: Option<Vec<(usize, usize)>>,
}

impl StartQueue {
    fn new(arena: &Arena, parents: &[usize]) -> Self {
        let mut order: Vec<u32> = Vec::new();
        let mut by_start: FxHashMap<u32, Vec<(usize, usize)>> = FxHashMap::default();
        for (parent_index, &parent) in parents.iter().enumerate() {
            for &child in &arena.trees[parent].children {
                let start = arena.trees[child].start;
                by_start
                    .entry(start)
                    .or_insert_with(|| {
                        order.push(start);
                        Vec::new()
                    })
                    .push((parent_index, child));
            }
        }
        let mut queue: Vec<(u32, Vec<(usize, usize)>)> = order
            .into_iter()
            .map(|start| (start, by_start.remove(&start).unwrap_or_default()))
            .collect();
        queue.sort_by_key(|(start, _)| *start);
        Self { queue, next_index: 0, pending_offset: 0, pending: None }
    }

    fn next(&mut self) -> Option<(u32, Vec<(usize, usize)>)> {
        let Some(pending) = self.pending.take() else {
            let event = self
                .queue
                .get_mut(self.next_index)
                .map(|(offset, trees)| (*offset, std::mem::take(trees)));
            self.next_index += 1;
            return event;
        };
        let Some((offset, _)) = self.queue.get(self.next_index) else {
            return Some((self.pending_offset, pending));
        };
        let offset = *offset;
        if self.pending_offset < offset {
            return Some((self.pending_offset, pending));
        }
        let (_, trees) = &mut self.queue[self.next_index];
        let mut trees = std::mem::take(trees);
        if self.pending_offset == offset {
            trees.extend(pending);
        } else {
            self.pending = Some(pending);
        }
        self.next_index += 1;
        Some((offset, trees))
    }
}
