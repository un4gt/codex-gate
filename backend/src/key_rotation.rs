use std::collections::HashMap;

use parking_lot::Mutex;

#[derive(Default)]
pub struct KeyRotationBook {
    offsets: Mutex<HashMap<i64, usize>>,
    route_offsets: Mutex<HashMap<String, usize>>,
}

impl KeyRotationBook {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn rotate_provider<T: Clone>(&self, provider_id: i64, keys: &[T]) -> Vec<T> {
        if keys.len() <= 1 {
            return keys.to_vec();
        }

        let mut offsets = self.offsets.lock();
        let offset = offsets.entry(provider_id).or_insert(0);
        let start = *offset % keys.len();
        *offset = offset.wrapping_add(1) % keys.len();
        drop(offsets);

        keys[start..]
            .iter()
            .chain(keys[..start].iter())
            .cloned()
            .collect()
    }

    pub fn rotate_route_in_place<T>(&self, route_key: &str, items: &mut [T]) {
        if items.len() <= 1 {
            return;
        }

        let mut offsets = self.route_offsets.lock();
        let offset = offsets.entry(route_key.to_string()).or_insert(0);
        let start = *offset % items.len();
        *offset = offset.wrapping_add(1) % items.len();
        drop(offsets);

        items.rotate_left(start);
    }
}

#[cfg(test)]
mod tests {
    use super::KeyRotationBook;

    #[test]
    fn rotate_route_advances_deterministically_per_route_key() {
        let book = KeyRotationBook::new();
        let mut a = vec![10, 20, 30];
        book.rotate_route_in_place("*", &mut a);
        assert_eq!(a, vec![10, 20, 30]);

        let mut b = vec![10, 20, 30];
        book.rotate_route_in_place("*", &mut b);
        assert_eq!(b, vec![20, 30, 10]);

        let mut c = vec![10, 20, 30];
        book.rotate_route_in_place("*", &mut c);
        assert_eq!(c, vec![30, 10, 20]);

        let mut d = vec![10, 20, 30];
        book.rotate_route_in_place("*", &mut d);
        assert_eq!(d, vec![10, 20, 30]);

        // Distinct route keys maintain independent cursors.
        let mut other = vec![10, 20, 30];
        book.rotate_route_in_place("gpt-5", &mut other);
        assert_eq!(other, vec![10, 20, 30]);
    }
}
