#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavigationDirection {
    Forward,
    Backward,
}

#[derive(Clone, Copy)]
pub enum Navigation {
    To(usize),
    Last,
    Relative(isize),
    PrevMark,
    NextMark,
    PrevFolder,
    NextFolder,
    SortedBack,
    SortedForward,
}

impl Navigation {
    pub fn direction(self) -> NavigationDirection {
        match self {
            Self::Last | Self::PrevMark | Self::SortedBack | Self::Relative(..0) => {
                NavigationDirection::Backward
            }
            Self::To(_)
            | Self::Relative(_)
            | Self::NextMark
            | Self::PrevFolder
            | Self::NextFolder
            | Self::SortedForward => NavigationDirection::Forward,
        }
    }
}
