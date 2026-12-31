// Flashing one board that is in download mode, over an esptool-js loader.

import {
  checkBoard, checkRanges, CHIP, Refused, TABLE_LEN, TABLE_OFFSET,
} from './images.js';

/**
 * Writes `images` (from `loadImages`) if the board is the one asked for.
 * Reads only the flash size and the partition table first.
 */
export async function flashBoard(loader, board, images, { onProgress } = {}) {
  checkRanges(images.map((i) => ({ name: i.name, offset: i.offset, size: i.data.length })));
  // No reset: the user has put the board in download mode.
  await loader.main('no_reset');
  if (loader.chip?.CHIP_NAME !== CHIP) throw new Refused(`Wrong chip. It must be an ${CHIP}.`);
  if (loader.secureDownloadMode) throw new Refused('This board is locked and can’t be flashed.');
  const flashSize = await loader.detectFlashSize();
  checkBoard(board, flashSize, await loader.readFlash(TABLE_OFFSET, TABLE_LEN));

  const total = images.reduce((sum, i) => sum + i.data.length, 0);
  await loader.writeFlash({
    fileArray: images.map(({ offset, data }) => ({ address: offset, data })),
    // As built: nothing in the images is rewritten.
    flashMode: 'keep',
    flashFreq: 'keep',
    flashSize: 'keep',
    eraseAll: false,
    compress: true,
    reportProgress: (index, written, size) => {
      const before = images.slice(0, index).reduce((sum, i) => sum + i.data.length, 0);
      onProgress?.((before + (images[index].data.length * written) / size) / total);
    },
  });
}
