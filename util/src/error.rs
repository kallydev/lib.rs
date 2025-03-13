use std::error::Error as StdError;
use std::{fmt, io};

struct ErrSource<T>(T);

impl<T: StdError + 'static> StdError for ErrSource<T> {
    #[inline]
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.0)
    }
}

impl<T: fmt::Debug> fmt::Debug for ErrSource<T> {
    #[inline]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl<T: fmt::Display> fmt::Display for ErrSource<T> {
    #[inline]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

pub trait IntoIoError {
    fn into_io_error_with<E: StdError + Send + Sync + 'static>(self, err: E) -> io::Error;
}

impl IntoIoError for io::ErrorKind {
    #[cold]
    fn into_io_error_with<E: StdError + Send + Sync + 'static>(self, err: E) -> io::Error {
        io::Error::new(self, ErrSource(err))
    }
}

pub trait ErrorChainDump: Sized {
    fn dump(self) -> ErrDump<Self> {
        ErrDump(self)
    }
}

pub struct ErrDump<E>(pub E);

impl<'a, E: std::error::Error + 'a> fmt::Debug for ErrDump<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> Result<(), fmt::Error> {
        fmt::Display::fmt(self, f)
    }
}

impl<'a, E: std::error::Error + 'a> fmt::Display for ErrDump<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> Result<(), fmt::Error> {
        let mut err: &(dyn std::error::Error + 'a)  = &self.0;
        fmt::Display::fmt(err, f)?;
        loop {
            let iohack = unsafe {
                std::mem::transmute::<&(dyn std::error::Error + '_), &(dyn std::error::Error + 'static)>(err)
            };
            err = if let Some(ioe) =  iohack.downcast_ref::<io::Error>().and_then(|e| e.get_ref()) {
                ioe
            } else if let Some(s) = err.source() {
                s
            } else {
                break;
            };
            f.write_str("; ")?;
            fmt::Display::fmt(err, f)?;
        }
        Ok(())
    }
}
