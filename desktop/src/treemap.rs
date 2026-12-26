//! Squarified treemap layout for the directory heat map: rectangles whose
//! areas are proportional to their weights and whose shapes are as square as
//! the greedy algorithm of Bruls, Huizing and van Wijk (2000) makes them, laid
//! out in the order given, most first, so the eye reads the hottest directory
//! at the top left however the window is sized.

/// A rectangle of the layout, in pixels, inside the rectangle laid out.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tile<T> {
    pub item: T,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

/// Lays `items` with their weights out over a `width`×`height` rectangle,
/// each tile's area proportional to its weight; items of no weight get no
/// tile, and nothing is laid out when there is no weight or no area.
pub fn squarify<T: Copy>(items: &[(T, u64)], width: f32, height: f32) -> Vec<Tile<T>> {
    let items: Vec<(T, u64)> = items
        .iter()
        .copied()
        .filter(|(_, weight)| *weight > 0)
        .collect();
    let total: u64 = items.iter().map(|(_, weight)| weight).sum();
    if total == 0 || !width.is_finite() || width <= 0.0 || !height.is_finite() || height <= 0.0 {
        return Vec::new();
    }
    let scale = (width * height) / total as f32;
    let weights: Vec<f32> = items
        .iter()
        .map(|(_, weight)| *weight as f32 * scale)
        .collect();
    let mut tiles = Vec::with_capacity(items.len());
    let (mut x, mut y) = (0.0, 0.0);
    let (mut w, mut h) = (width, height);
    let mut index = 0;
    while index < items.len() {
        let side = w.min(h);
        // The row grows while the worst aspect ratio in it does not.
        let (mut sum, mut most, mut least) = (0.0, 0.0_f32, f32::MAX);
        let start = index;
        while index < items.len() {
            let weight = weights[index];
            let (next_sum, next_most, next_least) =
                (sum + weight, most.max(weight), least.min(weight));
            if sum > 0.0
                && worst(next_sum, next_most, next_least, side) > worst(sum, most, least, side)
            {
                break;
            }
            (sum, most, least) = (next_sum, next_most, next_least);
            index += 1;
        }
        // The last row takes the rest of the rectangle, so rounding leaves no gap.
        let thickness = if index == items.len() {
            w.max(h)
        } else {
            sum / side
        };
        let mut offset = 0.0;
        for (k, &(item, _)) in items[start..index].iter().enumerate() {
            let length = weights[start + k] / thickness;
            tiles.push(if w >= h {
                Tile {
                    item,
                    x,
                    y: y + offset,
                    width: thickness,
                    height: length,
                }
            } else {
                Tile {
                    item,
                    x: x + offset,
                    y,
                    width: length,
                    height: thickness,
                }
            });
            offset += length;
        }
        if w >= h {
            x += thickness;
            w -= thickness;
        } else {
            y += thickness;
            h -= thickness;
        }
    }
    tiles
}

/// The worst aspect ratio of a row laid along a side of `side` pixels: the
/// row's thickest tile over its thinnest, each against the row's thickness.
fn worst(sum: f32, most: f32, least: f32, side: f32) -> f32 {
    let side_squared = side * side;
    let sum_squared = sum * sum;
    (side_squared * most / sum_squared).max(sum_squared / (side_squared * least))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The area of a tile, for the checks below.
    fn tile_area<T>(tile: &Tile<T>) -> f32 {
        tile.width * tile.height
    }

    /// The longer side over the shorter: 1 is a square.
    fn aspect<T>(tile: &Tile<T>) -> f32 {
        (tile.width / tile.height).max(tile.height / tile.width)
    }
    fn inside(tiles: &[Tile<usize>], width: f32, height: f32) -> bool {
        tiles.iter().all(|tile| {
            tile.x >= -0.01
                && tile.y >= -0.01
                && tile.x + tile.width <= width + 0.01
                && tile.y + tile.height <= height + 0.01
        })
    }

    fn apart(tiles: &[Tile<usize>]) -> bool {
        tiles.iter().enumerate().all(|(a, first)| {
            tiles.iter().skip(a + 1).all(|second| {
                first.x + first.width <= second.x + 0.01
                    || second.x + second.width <= first.x + 0.01
                    || first.y + first.height <= second.y + 0.01
                    || second.y + second.height <= first.y + 0.01
            })
        })
    }

    fn area(weights: &[u64], width: f32, height: f32) -> Vec<Tile<usize>> {
        squarify(
            &weights
                .iter()
                .enumerate()
                .map(|(i, w)| (i, *w))
                .collect::<Vec<_>>(),
            width,
            height,
        )
    }

    #[test]
    fn the_tiles_fill_the_rectangle_once_each_and_stay_apart() {
        for (weights, width, height) in [
            (vec![6, 6, 4, 3, 2, 2, 1], 100.0, 100.0),
            (vec![1, 1, 1, 1, 1, 1, 1, 1, 1, 1], 300.0, 80.0),
            (vec![100, 1, 1, 1], 80.0, 300.0),
            (vec![5], 120.0, 40.0),
            (vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12], 640.0, 480.0),
        ] {
            let tiles = area(&weights, width, height);
            assert_eq!(tiles.len(), weights.len());
            assert!(inside(&tiles, width, height), "{weights:?}");
            assert!(apart(&tiles), "{weights:?}");
            let total: f32 = tiles.iter().map(tile_area).sum();
            assert!((total - width * height).abs() < 0.5, "{weights:?}: {total}");
            let all: u64 = weights.iter().sum();
            for (tile, weight) in tiles.iter().zip(&weights) {
                let expected = width * height * *weight as f32 / all as f32;
                assert!(
                    (tile_area(tile) - expected).abs() < 0.5,
                    "{weights:?}: {} vs {expected}",
                    tile_area(tile)
                );
            }
        }
    }

    #[test]
    fn equal_weights_lay_out_near_squares() {
        let tiles = area(&[3, 3, 3, 3, 3, 3], 300.0, 300.0);
        assert!(tiles.iter().all(|tile| aspect(tile) < 2.0), "{tiles:?}");
    }

    #[test]
    fn zero_weights_get_no_tile_and_change_nothing() {
        let with = area(&[4, 0, 1], 100.0, 100.0);
        let without = area(&[4, 1], 100.0, 100.0);
        let shapes = |tiles: &[Tile<usize>]| {
            tiles
                .iter()
                .map(|t| (t.width, t.height))
                .collect::<Vec<_>>()
        };
        assert_eq!(shapes(&with), shapes(&without));
        assert_eq!(with.iter().map(|t| t.item).collect::<Vec<_>>(), [0, 2]);
        assert!(area(&[0, 0], 100.0, 100.0).is_empty());
        assert!(area(&[], 100.0, 100.0).is_empty());
        assert!(area(&[1, 2], 0.0, 100.0).is_empty());
        assert!(area(&[1, 2], 100.0, -1.0).is_empty());
    }

    #[test]
    fn the_hottest_tile_is_at_the_top_left() {
        let tiles = area(&[9, 5, 2, 1], 200.0, 100.0);
        assert_eq!(tiles[0].item, 0);
        assert_eq!((tiles[0].x, tiles[0].y), (0.0, 0.0));
        assert!(tile_area(&tiles[0]) >= tile_area(&tiles[1]));
    }
}
