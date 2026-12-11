//! Explicit page iteration over `nextToken` continuation.
use crate::Error;

/// A response page: its continuation token and its items.
pub trait Page {
    type Item;
    /// The token for the next page; `None` or empty on the last page.
    fn next_token(&self) -> Option<&str>;
    fn into_items(self) -> Vec<Self::Item>;
}

/// Pages of one paginated operation, fetched on demand.
///
/// Generated `<operation>_pages` methods return this. Iteration ends after a page without
/// a token, after an error, or when the server repeats the previous token.
pub struct Pages<F> {
    fetch: F,
    next: Option<String>,
    done: bool,
}

impl<F> Pages<F> {
    /// Pages fetched by `fetch(token)`, starting with no token.
    pub fn new(fetch: F) -> Self {
        Self {
            fetch,
            next: None,
            done: false,
        }
    }

    /// The next page, or `None` when there is none.
    pub async fn next_page<P>(&mut self) -> Option<Result<P, Error>>
    where
        F: AsyncFnMut(Option<String>) -> Result<P, Error>,
        P: Page,
    {
        if self.done {
            return None;
        }
        let sent = self.next.take();
        let result = (self.fetch)(sent.clone()).await;
        match &result {
            Ok(page) => match page.next_token().filter(|token| !token.is_empty()) {
                Some(token) if sent.as_deref() != Some(token) => self.next = Some(token.to_owned()),
                _ => self.done = true,
            },
            Err(_) => self.done = true,
        }
        Some(result)
    }

    /// Every item of every remaining page.
    ///
    /// # Errors
    ///
    /// The first page error.
    pub async fn all_items<P>(mut self) -> Result<Vec<P::Item>, Error>
    where
        F: AsyncFnMut(Option<String>) -> Result<P, Error>,
        P: Page,
    {
        let mut items = Vec::new();
        while let Some(page) = self.next_page().await {
            items.extend(page?.into_items());
        }
        Ok(items)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fake(Vec<u32>, Option<&'static str>);

    impl Page for Fake {
        type Item = u32;
        fn next_token(&self) -> Option<&str> {
            self.1
        }
        fn into_items(self) -> Vec<u32> {
            self.0
        }
    }

    #[tokio::test]
    async fn follows_tokens_until_the_last_page() {
        let mut seen = Vec::new();
        let pages = Pages::new(async |token: Option<String>| {
            seen.push(token.clone());
            Ok(match token.as_deref() {
                None => Fake(vec![1, 2], Some("b")),
                Some("b") => Fake(vec![3], Some("")),
                Some(_) => Fake(vec![99], None),
            })
        });
        assert_eq!(pages.all_items().await.unwrap(), vec![1, 2, 3]);
        assert_eq!(seen, vec![None, Some("b".to_owned())]);
    }

    #[tokio::test]
    async fn stops_on_a_repeated_token_and_after_an_error() {
        let mut calls = 0;
        let mut pages = Pages::new(async |_token: Option<String>| {
            calls += 1;
            Ok(Fake(vec![calls], Some("same")))
        });
        assert!(pages.next_page().await.is_some());
        assert!(pages.next_page().await.is_some());
        assert!(pages.next_page().await.is_none());

        let mut failing =
            Pages::new(async |_token: Option<String>| -> Result<Fake, Error> { Err(Error::Decode("boom".to_owned())) });
        assert!(failing.next_page().await.unwrap().is_err());
        assert!(failing.next_page().await.is_none());
    }
}
