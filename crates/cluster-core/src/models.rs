//! Main data models for cluster representation

use crate::types::AttributeVec;
use crate::types::{ClusterId, ClusterString, Kind, MessageString, SeatId, Status};
use serde::{Deserialize, Serialize};

pub type SeatVec = heapless::Vec<Seat, { crate::constants::MAX_SEATS_PER_CLUSTER }>;

pub type ZoneVec = heapless::Vec<Zone, { crate::constants::MAX_ZONES }>;

#[doc = "`ClusterUpdate`"]
#[derive(Deserialize, Serialize, Clone, Debug)]
pub struct ClusterUpdate {
    pub attributes: AttributeVec,
    pub id: ClusterId,
    pub name: ClusterString,
    pub zones: ZoneVec,
}

/// Every cluster, indexed by [`ClusterId`].
///
/// Serialized as `{"f0": Cluster, "f1": Cluster, ...}` (keys from
/// [`ClusterId::key`], in [`ClusterId::ALL`] order); unknown keys are
/// ignored, missing or repeated ones are an error.
#[derive(Clone, Debug)]
pub struct Layout {
    clusters: [Cluster; ClusterId::COUNT],
}

impl Layout {
    /// Build a layout from its clusters, in [`ClusterId::ALL`] order.
    pub const fn new(clusters: [Cluster; ClusterId::COUNT]) -> Self {
        Self { clusters }
    }

    /// The cluster for `id`, or `None` for [`ClusterId::Hidden`].
    pub const fn cluster(&self, id: ClusterId) -> Option<&Cluster> {
        match id.index() {
            Some(i) => Some(&self.clusters[i]),
            None => None,
        }
    }

    /// Mutable access to the cluster for `id`, or `None` for [`ClusterId::Hidden`].
    pub const fn cluster_mut(&mut self, id: ClusterId) -> Option<&mut Cluster> {
        match id.index() {
            Some(i) => Some(&mut self.clusters[i]),
            None => None,
        }
    }

    /// Every cluster with its id, in [`ClusterId::ALL`] order.
    pub fn iter(&self) -> impl Iterator<Item = (ClusterId, &Cluster)> {
        ClusterId::ALL.into_iter().zip(self.clusters.iter())
    }
}

/// JSON field names of a `Layout`, from [`ClusterId::key`].
const LAYOUT_FIELDS: [&str; ClusterId::COUNT] = {
    let mut fields = [""; ClusterId::COUNT];
    let mut i = 0;
    while i < ClusterId::COUNT {
        fields[i] = ClusterId::ALL[i].key();
        i += 1;
    }
    fields
};

impl Serialize for Layout {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut state = serializer.serialize_struct("Layout", ClusterId::COUNT)?;
        for (id, cluster) in self.iter() {
            state.serialize_field(id.key(), cluster)?;
        }
        state.end()
    }
}

impl<'de> Deserialize<'de> for Layout {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::{self, IgnoredAny, MapAccess, Visitor};

        /// A field name: the index of a known cluster, or `None` to skip.
        struct Key(Option<usize>);

        impl<'de> Deserialize<'de> for Key {
            fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                struct KeyVisitor;
                impl Visitor<'_> for KeyVisitor {
                    type Value = Key;
                    fn expecting(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
                        f.write_str("a cluster id")
                    }
                    fn visit_str<E: de::Error>(self, v: &str) -> Result<Key, E> {
                        Ok(Key(LAYOUT_FIELDS.iter().position(|k| *k == v)))
                    }
                }
                d.deserialize_identifier(KeyVisitor)
            }
        }

        struct LayoutVisitor;

        impl<'de> Visitor<'de> for LayoutVisitor {
            type Value = Layout;

            fn expecting(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
                f.write_str("a map of cluster id to cluster")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Layout, A::Error> {
                let mut slots: [Option<Cluster>; ClusterId::COUNT] =
                    [const { None }; ClusterId::COUNT];
                while let Some(Key(index)) = map.next_key()? {
                    match index {
                        Some(i) if slots[i].is_some() => {
                            return Err(de::Error::duplicate_field(LAYOUT_FIELDS[i]));
                        }
                        Some(i) => slots[i] = Some(map.next_value()?),
                        None => {
                            map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                if let Some(i) = slots.iter().position(Option::is_none) {
                    return Err(de::Error::missing_field(LAYOUT_FIELDS[i]));
                }
                Ok(Layout::new(slots.map(|slot| slot.expect("checked above"))))
            }
        }

        deserializer.deserialize_struct("Layout", &LAYOUT_FIELDS, LayoutVisitor)
    }
}

#[derive(Deserialize, Serialize, Clone, Debug)]
pub struct Seat {
    pub id: SeatId,
    pub kind: Kind,
    pub status: Status,
    pub x: usize,
    pub y: usize,
}

impl Seat {
    /// Get the display color for this seat based on its status and kind
    pub const fn color(&self) -> embedded_graphics::pixelcolor::Rgb565 {
        match self.status {
            Status::Free => self.status.color(),
            Status::Taken => self.kind.taken_color(),
            Status::Broken | Status::Reported => self.status.color(),
        }
    }
}

#[doc = "`Zone`"]
#[derive(Deserialize, Serialize, Clone, Debug)]
pub struct Zone {
    pub attributes: AttributeVec,
    pub name: ClusterString,
    pub x: usize,
    pub y: usize,
}

#[doc = "`Cluster`"]
#[derive(Deserialize, Serialize, Clone, Debug)]
pub struct Cluster {
    pub message: MessageString,
    pub attributes: AttributeVec,
    pub name: ClusterString,
    pub seats: SeatVec,
    pub zones: ZoneVec,
}

impl Cluster {
    /// Get the grid dimensions based on seat positions
    pub fn grid_size(&self) -> (usize, usize) {
        if self.seats.is_empty() {
            return (0, 0);
        }

        let min_x = self.seats.iter().map(|p| p.x).min().unwrap_or(0);
        let max_x = self.seats.iter().map(|p| p.x).max().unwrap_or(0);
        let min_y = self.seats.iter().map(|p| p.y).min().unwrap_or(0);
        let max_y = self.seats.iter().map(|p| p.y).max().unwrap_or(0);

        (max_x - min_x + 1, max_y - min_y + 1)
    }

    /// Calculate overall occupancy percentage
    pub fn occupancy_percentage(&self) -> u8 {
        let occupied = self
            .seats
            .iter()
            .filter(|s| s.status == Status::Taken)
            .count();

        if self.seats.is_empty() {
            0
        } else {
            ((occupied * 100) / self.seats.len()) as u8
        }
    }

    /// Get statistics for the cluster
    pub fn get_stats(&self) -> ClusterStats {
        let mut stats = ClusterStats::default();

        for seat in &self.seats {
            match seat.status {
                Status::Free => stats.available += 1,
                Status::Taken => stats.occupied += 1,
                Status::Broken => stats.out_of_order += 1,
                Status::Reported => {}
            }
        }

        stats.total = self.seats.len() as u16;
        stats
    }
}

/// Cluster statistics
#[derive(Clone, Copy, Debug, Default)]
pub struct ClusterStats {
    pub total: u16,
    pub available: u16,
    pub occupied: u16,
    pub out_of_order: u16,
    pub reserved: u16,
}

impl ClusterStats {
    pub const fn occupancy_percentage(&self) -> u8 {
        if self.total == 0 || self.occupied == 0 {
            0
        } else {
            ((self.occupied as u32 * 100) / self.total as u32) as u8
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::types::ClusterId;
    use crate::{empty_cluster, layout};

    #[test]
    fn cluster_ids_index_all() {
        extern crate std;
        for (i, id) in ClusterId::ALL.into_iter().enumerate() {
            assert_eq!(id.index(), Some(i));
            assert_eq!(id.key().parse::<ClusterId>().unwrap(), id);
            // cluster-net builds `/cluster/{id}` with Display.
            assert_eq!(std::format!("{id}"), id.key());
            let json = serde_json::to_string(&id).unwrap();
            assert_eq!(json.trim_matches('"'), id.key());
        }
        assert_eq!(ClusterId::Hidden.index(), None);
    }

    #[test]
    fn layout_json_round_trip() {
        // A Layout is ~67 KB; an unoptimized build holding several of them,
        // plus serde_json's frames, needs more than the default 2 MiB test
        // stack. (cluster-net's serde-json-core decode of one Layout fits.)
        extern crate std;
        std::thread::Builder::new()
            .stack_size(8 << 20)
            .spawn(layout_json_round_trip_body)
            .unwrap()
            .join()
            .unwrap();
    }

    fn layout_json_round_trip_body() {
        use crate::models::Layout;
        extern crate std;
        use std::{boxed::Box, string::ToString};

        let layout = Box::new(crate::sample::sample_layout().unwrap());
        let json = serde_json::to_string(&*layout).unwrap();
        // Same keys, in the same order as the derived struct wrote them.
        let positions: std::vec::Vec<usize> = ClusterId::ALL
            .iter()
            .map(|id| json.find(&std::format!(r#""{}":{{"#, id.key())).unwrap())
            .collect();
        assert!(positions.is_sorted(), "{positions:?}");
        assert!(json.starts_with(r#"{"f0":"#));

        let back: Box<Layout> = Box::new(serde_json::from_str(&json).unwrap());
        for (id, cluster) in layout.iter() {
            let other = back.cluster(id).unwrap();
            assert_eq!(cluster.name, other.name);
            assert_eq!(cluster.seats.len(), other.seats.len());
        }

        // Unknown keys are skipped...
        let extra = std::format!(r#"{{"zz":[1,{{"a":2}}],{}"#, &json[1..]);
        let extra: Box<Layout> = Box::new(serde_json::from_str(&extra).unwrap());
        assert_eq!(extra.cluster(ClusterId::F0).unwrap().seats.len(), 261);
        // ...missing ones are rejected.
        let err = serde_json::from_str::<Layout>(
            r#"{"f0":{"message":"","attributes":[],"name":"F0","seats":[],"zones":[]}}"#,
        )
        .unwrap_err();
        assert!(err.to_string().contains("missing field `f1`"), "{err}");
        // ...and so are repeated ones.
        let dup = std::format!(
            r#"{{"f0":{},{}"#,
            &json[6..json.find(r#","f1":"#).unwrap()],
            &json[1..]
        );
        let err = serde_json::from_str::<Layout>(&dup).unwrap_err();
        assert!(err.to_string().contains("duplicate field `f0`"), "{err}");
    }

    #[test]
    fn cluster_accessors_match_fields() {
        let mut l = layout! {
            f0: empty_cluster!("F0"),
            f1: empty_cluster!("F1"),
            f1b: empty_cluster!("F1B"),
            f2: empty_cluster!("F2"),
            f4: empty_cluster!("F4"),
            f6: empty_cluster!("F6")
        };
        let names = ["F0", "F1", "F1B", "F2", "F4", "F6"];
        for (id, name) in ClusterId::ALL.into_iter().zip(names) {
            assert_eq!(l.cluster(id).unwrap().name.as_str(), name);
            assert_eq!(l.cluster_mut(id).unwrap().name.as_str(), name);
        }
        assert!(l.cluster(ClusterId::Hidden).is_none());
    }
}
