//! Parsing for type annotations.
use super::{D, K, Parser, TextRange, Token};

impl Parser<'_> {
    pub(super) fn ty(&mut self) {
        if !self.enter() {
            return;
        }
        let cp = self.checkpoint();
        self.type_atom(false);
        while self.eat(K::Pipe) && !self.halted {
            self.wrap(cp, K::UnionType);
            self.type_atom(false);
            self.finish();
        }
        self.leave();
    }
    pub(super) fn record_type(&mut self, end: K) {
        self.start(K::RecordType);
        self.bump();
        while !matches!(self.peek(), K::Eof) && self.peek() != end && !self.halted {
            let before = self.cursor;
            self.start(K::RecordFieldType);
            self.expect(K::Ident);
            if end == K::RBrace {
                self.eat(K::Question);
            }
            self.expect(K::Colon);
            self.ty();
            self.finish();
            if !self.eat(K::Comma) {
                break;
            }
            self.progress(before);
        }
        self.expect(end);
        self.finish();
    }
    fn close_array_type(&mut self) {
        let tail = match self.peek() {
            K::Shr => K::Gt,
            K::ShrEq => K::Ge,
            K::Ge => K::Eq,
            _ => {
                self.expect(K::Gt);
                return;
            }
        };
        if self.halted {
            return;
        }
        self.trivia();
        let range = self.range();
        let middle = range.start() + crate::TextSize::from(1);
        if self.emit_token(Token {
            kind: K::Gt,
            range: TextRange::new(range.start(), middle),
        }) {
            self.split_token = Some(Token {
                kind: tail,
                range: TextRange::new(middle, range.end()),
            });
        }
    }
    pub(super) fn type_atom(&mut self, stop_union: bool) {
        match self.peek() {
            K::StringStart => {
                self.start(K::StringType);
                self.string_expr();
                self.finish();
            }
            K::LBrace => self.record_type(K::RBrace),
            K::Ident if self.text() == "array" && self.nth(1) == K::Lt => {
                self.start(K::ArrayType);
                self.bump();
                self.bump();
                self.ty();
                self.close_array_type();
                self.finish();
            }
            K::Ident | K::Null | K::Class => {
                self.start(K::TypeName);
                self.bump();
                while self.eat(K::ColonColon) && !self.halted {
                    self.expect(K::Ident);
                }
                self.finish();
            }
            K::LParen => {
                let cp = self.checkpoint();
                self.bump();
                let mut count = 0;
                let mut comma = false;
                while !matches!(self.peek(), K::RParen | K::Eof) && !self.halted {
                    let before = self.cursor;
                    self.ty();
                    count += 1;
                    if !self.eat(K::Comma) {
                        break;
                    }
                    comma = true;
                    self.progress(before);
                }
                self.expect(K::RParen);
                self.wrap(
                    cp,
                    if count == 1 && !comma {
                        K::GroupType
                    } else {
                        K::TupleType
                    },
                );
                self.finish();
            }
            K::Fn => {
                self.start(K::FunctionType);
                self.bump();
                self.expect(K::LParen);
                while !matches!(self.peek(), K::RParen | K::Eof) && !self.halted {
                    let before = self.cursor;
                    self.ty();
                    if !self.eat(K::Comma) {
                        break;
                    }
                    self.progress(before);
                }
                self.expect(K::RParen);
                self.expect(K::Arrow);
                if stop_union {
                    if self.enter() {
                        self.type_atom(true);
                        self.leave();
                    }
                } else {
                    self.ty();
                }
                self.finish();
            }
            _ => {
                self.start(K::Error);
                self.error(D::ExpectedType, "expected type annotation");
                if !matches!(
                    self.peek(),
                    K::Eof | K::Eq | K::Comma | K::RParen | K::LBrace | K::Semi | K::Pipe
                ) {
                    self.bump();
                }
                self.finish();
            }
        }
    }
}
