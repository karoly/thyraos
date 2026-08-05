//! STM32H745I-DISCO (UM2488, MB1381): the board IS `../board.dts`;
//! this crate is its compiled form and nothing more.

#![no_std]

thyra_hal::board_from_dts!();
