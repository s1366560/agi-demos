const OFFICE_MIME_TYPES = [
  'application/msword',
  'application/vnd.ms-excel',
  'application/vnd.ms-powerpoint',
  'application/vnd.openxmlformats-officedocument.wordprocessingml.document',
  'application/vnd.openxmlformats-officedocument.spreadsheetml.sheet',
  'application/vnd.openxmlformats-officedocument.presentationml.presentation',
];

export const isOfficeMimeType = (mime: string): boolean => OFFICE_MIME_TYPES.includes(mime);

export const isOfficeExtension = (filename: string): boolean => {
  const ext = filename.split('.').pop()?.toLowerCase();
  return ['doc', 'docx', 'xls', 'xlsx', 'ppt', 'pptx'].includes(ext || '');
};

/** True when the signed page can preview this file without a host renderer. */
export const isCanvasPreviewable = (mimeType: string, filename?: string): boolean => {
  const mime = mimeType.toLowerCase();
  return (
    mime === 'application/pdf' ||
    mime.startsWith('image/') ||
    mime.startsWith('video/') ||
    mime.startsWith('audio/') ||
    isOfficeMimeType(mime) ||
    (filename ? isOfficeExtension(filename) : false)
  );
};
