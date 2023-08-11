/// Trait to help insert commas, etc. in printed lists of iterated things
pub trait IdentifyLast: Iterator + Sized {
    fn identify_last(self) -> LastIter<Self>;
    fn peek_prev(self) -> PrevIter<Self>;
}

impl<It> IdentifyLast for It
where It: Iterator
{
    fn identify_last(mut self) -> LastIter<Self> {
        let e = self.next();
        LastIter { iter: self, buffer: e }
    }
    fn peek_prev(self) -> PrevIter<Self> {
        PrevIter { iter: self, prev: None }
    }
}

pub struct PrevIter<It>
where It: Iterator
{
    iter: It,
    prev: Option<It::Item>,
}

pub struct LastIter<It>
where It: Iterator
{
    iter: It,
    buffer: Option<It::Item>,
}

impl<It> Iterator for LastIter<It>
where It: Iterator
{
    type Item = (bool, It::Item);

    fn next(&mut self) -> Option<Self::Item> {
        match self.buffer.take() {
            None => None,
            Some(e) => match self.iter.next() {
                None => Some((true, e)),
                Some(f) => {
                    self.buffer = Some(f);
                    Some((false, e))
                },
            },
        }
    }
}

impl<It> Iterator for PrevIter<It>
where It: Iterator, It::Item: Clone
{
    type Item = (Option<It::Item>, It::Item);

    fn next(&mut self) -> Option<Self::Item> {
        let this = self.iter.next()?;
        let prev = self.prev.replace(this.clone());
        Some((prev, this))
    }
}
