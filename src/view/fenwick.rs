//! Fenwick (binary indexed) tree over block heights: O(log n) prefix sums, point updates
//! and "which block contains y" lookups. Heights are f64 so a 4 MB document (millions of
//! pixels tall) keeps sub-pixel precision.

pub struct Fenwick {
    /// 1-based tree array; t[0] is unused.
    t: Vec<f64>,
    /// Plain heights, 0-based, so single values can be read in O(1).
    v: Vec<f64>,
    /// Largest power of two <= n, for the descent in `find`.
    top_bit: usize,
}

impl Fenwick {
    pub fn new() -> Fenwick {
        Fenwick { t: vec![0.0], v: Vec::new(), top_bit: 0 }
    }

    /// Rebuild from plain heights in O(n).
    pub fn build(&mut self, heights: impl Iterator<Item = f64>) {
        self.v.clear();
        self.v.extend(heights);
        let n = self.v.len();
        self.t.clear();
        self.t.push(0.0);
        self.t.extend_from_slice(&self.v);
        for i in 1..=n {
            let j = i + (i & i.wrapping_neg());
            if j <= n {
                self.t[j] += self.t[i];
            }
        }
        self.top_bit = if n == 0 { 0 } else { 1 << (usize::BITS - 1 - n.leading_zeros()) };
    }

    pub fn get(&self, i: usize) -> f64 {
        self.v[i]
    }

    pub fn set(&mut self, i: usize, h: f64) {
        let d = h - self.v[i];
        if d == 0.0 {
            return;
        }
        self.v[i] = h;
        let mut j = i + 1;
        while j < self.t.len() {
            self.t[j] += d;
            j += j & j.wrapping_neg();
        }
    }

    /// Sum of heights of blocks 0..i (the y of block i's top).
    pub fn prefix(&self, i: usize) -> f64 {
        let mut s = 0.0;
        let mut j = i.min(self.v.len());
        while j > 0 {
            s += self.t[j];
            j &= j - 1;
        }
        s
    }

    pub fn total(&self) -> f64 {
        self.prefix(self.v.len())
    }

    /// Block containing y: the largest i with prefix(i) <= y, clamped to the last block.
    /// Returns (i, y - prefix(i)).
    pub fn find(&self, y: f64) -> (usize, f64) {
        let n = self.v.len();
        if n == 0 {
            return (0, 0.0);
        }
        let mut pos = 0;
        let mut rem = y.max(0.0);
        let mut bit = self.top_bit;
        while bit > 0 {
            let nx = pos + bit;
            if nx <= n && self.t[nx] <= rem {
                pos = nx;
                rem -= self.t[nx];
            }
            bit >>= 1;
        }
        if pos >= n {
            // y is past the end: last block, offset from its top.
            let last = n - 1;
            return (last, y - self.prefix(last));
        }
        (pos, rem)
    }
}

#[cfg(test)]
mod tests {
    use super::Fenwick;

    #[test]
    fn prefix_find_set() {
        let mut f = Fenwick::new();
        f.build([10.0, 20.0, 30.0, 40.0, 50.0].into_iter());
        assert_eq!(f.prefix(0), 0.0);
        assert_eq!(f.prefix(3), 60.0);
        assert_eq!(f.total(), 150.0);
        assert_eq!(f.find(0.0), (0, 0.0));
        assert_eq!(f.find(9.5), (0, 9.5));
        assert_eq!(f.find(10.0), (1, 0.0));
        assert_eq!(f.find(65.0), (3, 5.0));
        f.set(1, 5.0);
        assert_eq!(f.prefix(3), 45.0);
        assert_eq!(f.find(16.0), (2, 1.0));
        assert_eq!(f.find(500.0).0, 4);
    }
}
