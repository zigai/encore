use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::mem;

// Longest record kept, without its newline.
pub(super) const MAX_RECORD: usize = 4 * 1024 * 1024;

const CHUNK: usize = 64 * 1024;
const SAMPLE: usize = 64;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Line {
    Text(Vec<u8>),
    Oversized,
}

// Collects bytes into lines while holding at most `MAX_RECORD` of them.
#[derive(Debug, Default)]
pub(super) struct Splitter {
    partial: Vec<u8>,
    oversized: bool,
}

impl Splitter {
    // Consumes `input` up to and including the next newline.
    pub(super) fn push(&mut self, input: &mut &[u8]) -> Option<Line> {
        let newline = input.iter().position(|&byte| return byte == b'\n');
        let (head, tail) = input
            .split_at_checked(newline.unwrap_or(input.len()))
            .unwrap_or((input, &[]));

        if !self.oversized {
            if self.partial.len() + head.len() > MAX_RECORD {
                self.oversized = true;
                self.partial = Vec::new();
            } else {
                self.partial.extend_from_slice(head);
            }
        }

        if newline.is_none() {
            *input = tail;
            return None;
        }
        *input = tail.get(1..).unwrap_or_default();

        return self
            .finish()
            .or_else(|| return Some(Line::Text(Vec::new())));
    }

    // Takes what is left as a line of its own.
    pub(super) fn finish(&mut self) -> Option<Line> {
        if mem::take(&mut self.oversized) {
            return Some(Line::Oversized);
        }
        if self.partial.is_empty() {
            return None;
        }
        return Some(Line::Text(mem::take(&mut self.partial)));
    }

    pub(super) fn partial(&self) -> &[u8] {
        return &self.partial;
    }
}

#[derive(Debug)]
pub(super) enum Next {
    Line(Line),
    // Nothing more is complete yet.
    End,
    // The file was truncated or rewritten under the reader.
    Replaced,
}

// Reads the lines of one open file, which may grow or be truncated meanwhile.
#[derive(Debug)]
pub(super) struct LineReader {
    file: File,
    // Bytes of the file taken so far.
    offset: u64,
    chunk: Vec<u8>,
    position: usize,
    splitter: Splitter,
    // Number of the last line returned, unknown after skipping to the end.
    number: Option<u64>,
    // The first and last bytes taken, to notice that they changed.
    head: Vec<u8>,
    tail: Vec<u8>,
}

impl LineReader {
    pub(super) fn new(file: File) -> Self {
        return Self {
            file,
            offset: 0,
            chunk: Vec::new(),
            position: 0,
            splitter: Splitter::default(),
            number: Some(0),
            head: Vec::new(),
            tail: Vec::new(),
        };
    }

    pub(super) fn file(&self) -> &File {
        return &self.file;
    }

    pub(super) const fn number(&self) -> Option<u64> {
        return self.number;
    }

    pub(super) fn partial(&self) -> &[u8] {
        return self.splitter.partial();
    }

    pub(super) fn next_line(&mut self) -> io::Result<Next> {
        loop {
            let mut rest = self.chunk.get(self.position..).unwrap_or_default();
            if !rest.is_empty() {
                let line = self.splitter.push(&mut rest);
                self.position = self.chunk.len() - rest.len();
                if let Some(line) = line {
                    self.count();
                    return Ok(Next::Line(line));
                }
                continue;
            }

            if !self.is_intact()? {
                return Ok(Next::Replaced);
            }
            let mut chunk = mem::take(&mut self.chunk);
            chunk.resize(CHUNK, 0);
            self.file.seek(SeekFrom::Start(self.offset))?;
            let count = self.file.read(&mut chunk)?;
            chunk.truncate(count);
            self.position = 0;

            // A truncation between the check and the read would give foreign bytes.
            if !self.is_intact()? {
                return Ok(Next::Replaced);
            }
            if count == 0 {
                return Ok(Next::End);
            }
            self.sample(&chunk);
            self.offset += chunk.len() as u64;
            self.chunk = chunk;
        }
    }

    // Takes an unterminated last line, for a file that will not grow.
    pub(super) fn finish(&mut self) -> Option<Line> {
        let line = self.splitter.finish();
        if line.is_some() {
            self.count();
        }
        return line;
    }

    pub(super) fn rewind(&mut self) {
        self.offset = 0;
        self.chunk.clear();
        self.position = 0;
        self.splitter = Splitter::default();
        self.number = Some(0);
        self.head.clear();
        self.tail.clear();
    }

    pub(super) fn seek_to(&mut self, offset: u64) -> io::Result<()> {
        self.rewind();
        self.number = None;
        self.offset = offset;
        self.sample_boundary()?;
        return Ok(());
    }

    // Moves past every complete line without reading the history.
    pub(super) fn skip_to_end(&mut self) -> io::Result<()> {
        let length = self.file.seek(SeekFrom::End(0))?;
        let floor = length.saturating_sub(MAX_RECORD as u64);
        let mut end = length;
        let mut buffer = vec![0; CHUNK];
        let mut boundary = None;

        while end > floor && boundary.is_none() {
            let start = end.saturating_sub(CHUNK as u64).max(floor);
            let size = usize::try_from(end - start).unwrap_or(CHUNK);
            buffer.resize(size, 0);
            self.read_at(start, &mut buffer)?;
            boundary = buffer
                .iter()
                .rposition(|&byte| return byte == b'\n')
                .map(|index| return start + index as u64 + 1);
            end = start;
        }

        self.rewind();
        self.number = None;
        self.offset = match boundary {
            Some(boundary) => boundary,
            // A line longer than a record may be: drop the rest of it as well.
            None if floor > 0 => {
                self.splitter.oversized = true;
                length
            }
            None => 0,
        };
        self.sample_boundary()?;
        return Ok(());
    }

    fn sample_boundary(&mut self) -> io::Result<()> {
        let size = usize::try_from(self.offset).unwrap_or(SAMPLE).min(SAMPLE);
        let mut head = vec![0; size];
        self.read_at(0, &mut head)?;
        let mut tail = vec![0; size];
        self.read_at(self.offset - size as u64, &mut tail)?;
        self.head = head;
        self.tail = tail;
        return Ok(());
    }

    fn count(&mut self) {
        if let Some(number) = &mut self.number {
            *number += 1;
        }
    }

    fn read_at(&mut self, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        self.file.seek(SeekFrom::Start(offset))?;
        return self.file.read_exact(buffer);
    }

    fn sample(&mut self, bytes: &[u8]) {
        let wanted = SAMPLE.saturating_sub(self.head.len()).min(bytes.len());
        self.head
            .extend_from_slice(bytes.get(..wanted).unwrap_or_default());

        let last = bytes.len().saturating_sub(SAMPLE);
        self.tail
            .extend_from_slice(bytes.get(last..).unwrap_or_default());
        let excess = self.tail.len().saturating_sub(SAMPLE);
        self.tail.drain(..excess);
    }

    fn is_intact(&mut self) -> io::Result<bool> {
        if self.file.metadata()?.len() < self.offset {
            return Ok(false);
        }
        let head = self.holds(0, self.head.len(), true);
        let start = self.offset - self.tail.len() as u64;
        let tail = self.holds(start, self.tail.len(), false);
        return match (head, tail) {
            (Ok(head), Ok(tail)) => Ok(head && tail),
            // Shrunk since the length was checked.
            (Err(err), _) | (_, Err(err)) if err.kind() == io::ErrorKind::UnexpectedEof => {
                Ok(false)
            }
            (Err(err), _) | (_, Err(err)) => Err(err),
        };
    }

    fn holds(&mut self, offset: u64, size: usize, head: bool) -> io::Result<bool> {
        let mut buffer = [0; SAMPLE];
        let Some(buffer) = buffer.get_mut(..size) else {
            return Ok(false);
        };
        self.read_at(offset, buffer)?;
        let expected = if head { &self.head } else { &self.tail };
        return Ok(buffer == expected.as_slice());
    }
}
