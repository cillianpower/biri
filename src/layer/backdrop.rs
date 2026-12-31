//! Backdrop surfaces that belong to one workspace: whose picture is behind everything.
//!
//! What is in the backdrop stays put while the workspaces go by. A workspace can have a surface of
//! its own there (see [`MappedLayer::workspace_id`]), which comes in over the shared ones as far as
//! the switch to its workspace has come. In the overview each workspace is a pane onto its picture:
//! where that isn't the one behind everything, the workspace shows it within its own bounds, in the
//! same place on the screen, so there is nothing to see when the one behind has become it.
//!
//! [`MappedLayer::workspace_id`]: super::MappedLayer::workspace_id

#[derive(Debug, Default, Clone, PartialEq)]
pub struct BackdropPictures {
    /// Workspaces with a picture of their own.
    own: Vec<u64>,
    /// Whether there is one for all the others.
    shared: bool,
    /// The workspaces in the middle of the screen, and how much each is there: one, or two in the
    /// order they are in.
    middle: Vec<(u64, f32)>,
    /// How far open the overview is.
    overview: f32,
}

impl BackdropPictures {
    pub fn new(own: Vec<u64>, shared: bool, middle: Vec<(u64, f32)>, overview: f32) -> Self {
        Self {
            own,
            shared,
            middle,
            overview: overview.clamp(0., 1.),
        }
    }

    /// The workspace whose picture this one shows, `None` for the shared one.
    pub fn picture_of(&self, id: u64) -> Option<u64> {
        self.own.contains(&id).then_some(id)
    }

    /// The workspaces' own pictures over the shared one, topmost first, with their opacity.
    pub fn over_shared(&self) -> Vec<(u64, f32)> {
        // With both see-through, the shared one would show halfway from one to the other. So one
        // comes in over the other. Alone, it comes and goes over the shared one.
        let mut rv: Vec<(u64, f32)> = Vec::new();
        for &(id, share) in self.middle.iter().rev() {
            if share > 0. && self.own.contains(&id) {
                rv.push((id, if rv.is_empty() { share } else { 1. }));
            }
        }
        rv
    }

    /// How much of its picture a workspace shows within its own bounds.
    pub fn within(&self, id: u64) -> f32 {
        let picture = self.picture_of(id);
        if picture.is_none() && !self.shared {
            return 0.;
        }
        // Nothing where all that is behind it is the same.
        let mut behind = self.middle.iter().filter(|(_, share)| *share > 0.);
        if behind.all(|(other, _)| self.picture_of(*other) == picture) {
            return 0.;
        }
        self.overview
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pictures(own: &[u64], middle: &[(u64, f32)], overview: f32) -> BackdropPictures {
        BackdropPictures::new(own.to_vec(), true, middle.to_vec(), overview)
    }

    #[test]
    fn shared_picture_is_left_alone() {
        let p = pictures(&[], &[(1, 0.4), (2, 0.6)], 1.);
        assert_eq!(p.over_shared(), []);
        assert_eq!([1, 2, 3].map(|id| p.within(id)), [0., 0., 0.]);
    }

    #[test]
    fn own_picture_comes_and_goes_with_its_workspace() {
        let at = |own: &[u64], share: f32| {
            pictures(own, &[(1, 1. - share), (2, share)], 0.).over_shared()
        };
        assert_eq!(at(&[2], 0.), []);
        assert_eq!(at(&[2], 0.25), [(2, 0.25)]);
        assert_eq!(at(&[2], 1.), [(2, 1.)]);
        assert_eq!(at(&[1], 0.), [(1, 1.)]);
        assert_eq!(at(&[1], 0.25), [(1, 0.75)]);
        assert_eq!(at(&[1], 1.), []);
    }

    #[test]
    fn between_two_own_pictures_the_shared_one_never_shows() {
        let at = |share: f32| pictures(&[1, 2], &[(1, 1. - share), (2, share)], 0.).over_shared();
        assert_eq!(at(0.), [(1, 1.)]);
        assert_eq!(at(0.25), [(2, 0.25), (1, 1.)]);
        assert_eq!(at(1.), [(2, 1.)]);
    }

    #[test]
    fn overview_shows_the_pictures_that_are_not_behind_it() {
        let within = |own: &[u64], middle: &[(u64, f32)], overview: f32| {
            let p = pictures(own, middle, overview);
            [1, 2, 3].map(|id| p.within(id))
        };
        assert_eq!(within(&[2], &[(1, 1.)], 1.), [0., 1., 0.]);
        assert_eq!(within(&[2], &[(2, 1.)], 1.), [1., 0., 1.]);
        // On the way, everyone's: what is behind them is halfway between.
        assert_eq!(within(&[2], &[(1, 0.75), (2, 0.25)], 0.5), [0.5, 0.5, 0.5]);
        // Nothing of it with the overview closed.
        assert_eq!(within(&[2], &[(1, 0.75), (2, 0.25)], 0.), [0., 0., 0.]);
    }

    #[test]
    fn no_shared_picture_to_show() {
        let p = BackdropPictures::new(vec![2], false, vec![(2, 1.)], 1.);
        assert_eq!(p.within(1), 0.);
    }
}
