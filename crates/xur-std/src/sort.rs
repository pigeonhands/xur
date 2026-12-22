//! Sorting with a comparison that can fail, or that is not an order at all.

use std::cmp::Ordering;

/// Sorts `items` by `compare`, stably, stopping at the first error.
///
/// A script's comparison function may raise, and need not describe a total
/// order. This merge sort asks nothing of it: whatever it answers, the result
/// is some arrangement of the same items, and an error leaves `items` as they
/// were.
pub(crate) fn try_sort_by<T: Clone, E>(
    items: &mut Vec<T>,
    mut compare: impl FnMut(&T, &T) -> Result<Ordering, E>,
) -> Result<(), E> {
    let mut sorted = items.clone();
    let mut merged = Vec::with_capacity(sorted.len());
    let mut run_length = 1;
    while run_length < sorted.len() {
        merged.clear();
        for pair in sorted.chunks(run_length * 2) {
            let (left, right) = pair.split_at(run_length.min(pair.len()));
            let (mut left_at, mut right_at) = (0, 0);
            while left_at < left.len() && right_at < right.len() {
                // The right item goes first only when it is strictly less,
                // which keeps equal items in their original order.
                if compare(&right[right_at], &left[left_at])? == Ordering::Less {
                    merged.push(right[right_at].clone());
                    right_at += 1;
                } else {
                    merged.push(left[left_at].clone());
                    left_at += 1;
                }
            }
            merged.extend_from_slice(&left[left_at..]);
            merged.extend_from_slice(&right[right_at..]);
        }
        std::mem::swap(&mut sorted, &mut merged);
        run_length *= 2;
    }
    *items = sorted;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sorts_stably() {
        let mut items = vec![(2, 'a'), (1, 'b'), (2, 'c'), (0, 'd'), (1, 'e')];
        try_sort_by(&mut items, |a, b| Ok::<_, ()>(a.0.cmp(&b.0))).unwrap();
        assert_eq!(items, [(0, 'd'), (1, 'b'), (1, 'e'), (2, 'a'), (2, 'c')]);
    }

    #[test]
    fn agrees_with_the_standard_sort() {
        let mut items: Vec<u32> = (0..1000).map(|i| (i * 7919) % 1013).collect();
        let mut expected = items.clone();
        expected.sort();
        try_sort_by(&mut items, |a, b| Ok::<_, ()>(a.cmp(b))).unwrap();
        assert_eq!(items, expected);
    }

    #[test]
    fn an_error_leaves_the_items_alone() {
        let mut items = vec![3, 1, 2];
        let failed = try_sort_by(&mut items, |a, _| {
            if *a == 1 {
                Err("no")
            } else {
                Ok(Ordering::Less)
            }
        });
        assert_eq!(failed, Err("no"));
        assert_eq!(items, [3, 1, 2]);
    }
}
