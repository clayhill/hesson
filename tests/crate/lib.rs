//! A small crate with one of everything that the binding generator has to deal with.
use std::collections::HashMap;
use std::fmt;

/// Holds words, in order.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Shelf {
    /// What is written on it.
    pub label: String,
    words: Vec<String>,
}

#[derive(Debug, PartialEq)]
pub enum Problem {
    Empty,
    TooLong(usize),
}
impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Problem::Empty => write!(f, "nothing to add"),
            Problem::TooLong(n) => write!(f, "{n} letters is too long"),
        }
    }
}

/// A word on a shelf.
#[derive(Clone, Copy)]
pub struct Word<'a> {
    text: &'a str,
}
impl<'a> Word<'a> {
    pub fn text(&self) -> &'a str {
        self.text
    }
    /// The part after the first `n` letters.
    pub fn after(&self, n: usize) -> Word<'a> {
        Word { text: &self.text[n..] }
    }
}

/// Goes over the words, one at a time.
pub struct Words<'a>(std::slice::Iter<'a, String>);
impl<'a> Iterator for Words<'a> {
    type Item = Word<'a>;
    fn next(&mut self) -> Option<Word<'a>> {
        self.0.next().map(|text| Word { text })
    }
}

/// Changes a shelf until it is dropped.
pub struct Editor<'s> {
    shelf: &'s mut Shelf,
}
impl Editor<'_> {
    pub fn push(&mut self, word: &str) -> &mut Self {
        self.shelf.words.push(word.into());
        self
    }
}

/// Anything that can name a place on a shelf.
pub trait Place {
    fn find(&self, shelf: &Shelf) -> Option<usize>;
}
impl Place for usize {
    fn find(&self, shelf: &Shelf) -> Option<usize> {
        (*self < shelf.words.len()).then_some(*self)
    }
}
impl Place for &str {
    fn find(&self, shelf: &Shelf) -> Option<usize> {
        shelf.words.iter().position(|w| w == self)
    }
}

impl Shelf {
    pub fn new(label: &str) -> Shelf {
        Shelf { label: label.into(), words: vec![] }
    }
    /// Adds a word
    /// at the end.
    pub fn add(&mut self, word: impl Into<String>) -> Result<usize, Problem> {
        let word = word.into();
        match word.len() {
            0 => Err(Problem::Empty),
            n if n > 10 => Err(Problem::TooLong(n)),
            _ => {
                self.words.push(word);
                Ok(self.words.len())
            }
        }
    }
    pub fn len(&self) -> usize {
        self.words.len()
    }
    pub fn is_empty(&self) -> bool {
        self.words.is_empty()
    }
    pub fn get<P: Place>(&self, place: P) -> Option<Word<'_>> {
        place.find(self).map(|i| Word { text: &self.words[i] })
    }
    pub fn iter(&self) -> Words<'_> {
        Words(self.words.iter())
    }
    pub fn edit(&mut self) -> Editor<'_> {
        Editor { shelf: self }
    }
    pub fn counts(&self) -> HashMap<char, usize> {
        let mut h = HashMap::new();
        for c in self.words.iter().flat_map(|w| w.chars().take(1)) {
            *h.entry(c).or_default() += 1;
        }
        h
    }
    /// Calls the closure for each word and keeps what it returns.
    pub fn visit<T, F: FnMut(&Word) -> Result<T, Problem>>(&self, mut f: F) -> Result<Vec<T>, Problem> {
        self.words.iter().map(|text| f(&Word { text })).collect()
    }
    pub fn into_words(self) -> Vec<String> {
        self.words
    }
    pub fn raw(&self) -> *const Shelf {
        self
    }
    /// # Safety
    /// None at all.
    pub unsafe fn wild(&self) {}
    pub async fn later(&self) {}
}

/// Settings that are passed on by value.
pub struct Setup {
    size: u8,
    name: Option<String>,
}
impl Setup {
    pub fn new() -> Setup {
        Setup { size: 1, name: None }
    }
    pub fn size(mut self, size: u8) -> Setup {
        self.size = size;
        self
    }
    pub fn name(mut self, name: Option<&str>) -> Setup {
        self.name = name.map(String::from);
        self
    }
    pub fn describe(&self) -> String {
        format!("{} of size {}", self.name.as_deref().unwrap_or("something"), self.size)
    }
}

/// Keeps words that belong to someone else.
#[derive(Default)]
pub struct Borrowing<'a> {
    words: Vec<&'a str>,
}
impl<'a> Borrowing<'a> {
    pub fn keep(&mut self, word: &'a str) {
        self.words.push(word);
    }
    pub fn keep_word(&mut self, word: Word<'a>) {
        self.words.push(word.text);
    }
}
pub fn borrowing<'a>(first: &'a Shelf) -> Borrowing<'a> {
    Borrowing { words: first.words.iter().map(|w| w.as_str()).collect() }
}

/// Only for words that live forever.
pub fn leak(word: Word<'static>) -> &'static str {
    word.text
}
pub fn leak_any<'a>(word: Word<'a>) -> usize
where
    Word<'a>: 'static,
{
    word.text.len()
}

pub mod math {
    pub fn total(numbers: &[i32]) -> i64 {
        numbers.iter().map(|n| *n as i64).sum()
    }
}

/// Waits, as a call to a server or a database does.
pub fn wait(ms: u64) -> u64 {
    std::thread::sleep(std::time::Duration::from_millis(ms));
    ms
}
impl Shelf {
    pub fn wait_for(&mut self, word: &str, ms: u64) -> usize {
        wait(ms);
        self.words.push(word.into());
        self.words.len()
    }
}

/// Belongs to the thread that made it.
pub struct Local {
    count: std::rc::Rc<std::cell::Cell<i32>>,
}
impl Local {
    pub fn new() -> Local {
        Local { count: Default::default() }
    }
    pub fn add(&self) -> i32 {
        self.count.set(self.count.get() + 1);
        self.count.get()
    }
}
