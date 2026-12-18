use crate::emu::Emu;

impl Emu {
    pub fn fls(&self) -> &Vec<u64> {
        &self.current_thread().windows.fls
    }

    pub fn fls_mut(&mut self) -> &mut Vec<u64> {
        &mut self.current_thread_mut().windows.fls
    }
}
