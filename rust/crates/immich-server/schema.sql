PRAGMA foreign_keys = ON;

CREATE TABLE IF NOT EXISTS cluster_group (
  id TEXT PRIMARY KEY,
  name TEXT,
  createdAt TEXT NOT NULL,
  updatedAt TEXT NOT NULL,
  updateId TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS user (
  id TEXT PRIMARY KEY,
  email TEXT NOT NULL UNIQUE,
  password TEXT,
  pinCode TEXT,
  createdAt TEXT NOT NULL,
  profileImagePath TEXT NOT NULL DEFAULT '',
  isAdmin INTEGER NOT NULL DEFAULT 0,
  shouldChangePassword INTEGER NOT NULL DEFAULT 1,
  avatarColor TEXT,
  deletedAt TEXT,
  oauthId TEXT,
  updatedAt TEXT NOT NULL,
  storageLabel TEXT UNIQUE,
  name TEXT NOT NULL DEFAULT '',
  quotaSizeInBytes INTEGER,
  quotaUsageInBytes INTEGER NOT NULL DEFAULT 0,
  status TEXT NOT NULL DEFAULT 'active',
  profileChangedAt TEXT NOT NULL,
  updateId TEXT NOT NULL,
  clusterGroupId TEXT NOT NULL REFERENCES cluster_group(id)
);

CREATE TABLE IF NOT EXISTS user_metadata (
  userId TEXT NOT NULL REFERENCES user(id) ON DELETE CASCADE,
  key TEXT NOT NULL,
  value TEXT NOT NULL,
  updateId TEXT NOT NULL,
  updatedAt TEXT NOT NULL,
  PRIMARY KEY (userId, key)
);

CREATE TABLE IF NOT EXISTS session (
  id TEXT PRIMARY KEY,
  token BLOB NOT NULL,
  createdAt TEXT NOT NULL,
  updatedAt TEXT NOT NULL,
  expiresAt TEXT,
  userId TEXT NOT NULL REFERENCES user(id) ON DELETE CASCADE,
  parentId TEXT,
  deviceType TEXT NOT NULL DEFAULT '',
  deviceOS TEXT NOT NULL DEFAULT '',
  appVersion TEXT,
  updateId TEXT NOT NULL,
  isPendingSyncReset INTEGER NOT NULL DEFAULT 0,
  pinExpiresAt TEXT,
  oauthSid TEXT,
  oauthBearerToken TEXT
);
CREATE INDEX IF NOT EXISTS session_token_idx ON session(token);

CREATE TABLE IF NOT EXISTS session_sync_checkpoint (
  sessionId TEXT NOT NULL REFERENCES session(id) ON DELETE CASCADE,
  type TEXT NOT NULL,
  ack TEXT NOT NULL,
  createdAt TEXT NOT NULL,
  updatedAt TEXT NOT NULL,
  updateId TEXT NOT NULL,
  isPendingReset INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY (sessionId, type)
);

CREATE TABLE IF NOT EXISTS api_key (
  id TEXT PRIMARY KEY,
  name TEXT NOT NULL,
  key BLOB NOT NULL,
  userId TEXT NOT NULL REFERENCES user(id) ON DELETE CASCADE,
  createdAt TEXT NOT NULL,
  updatedAt TEXT NOT NULL,
  permissions TEXT NOT NULL,
  updateId TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS api_key_key_idx ON api_key(key);

CREATE TABLE IF NOT EXISTS system_metadata (
  key TEXT PRIMARY KEY,
  value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS version_history (
  id TEXT PRIMARY KEY,
  createdAt TEXT NOT NULL,
  version TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS asset (
  id TEXT PRIMARY KEY,
  ownerId TEXT NOT NULL REFERENCES user(id) ON DELETE CASCADE,
  type TEXT NOT NULL,
  originalPath TEXT NOT NULL,
  fileCreatedAt TEXT NOT NULL,
  fileModifiedAt TEXT NOT NULL,
  isFavorite INTEGER NOT NULL DEFAULT 0,
  duration INTEGER,
  checksum BLOB NOT NULL,
  checksumAlgorithm TEXT NOT NULL DEFAULT 'sha1',
  livePhotoVideoId TEXT,
  updatedAt TEXT NOT NULL,
  createdAt TEXT NOT NULL,
  originalFileName TEXT NOT NULL,
  thumbhash BLOB,
  isOffline INTEGER NOT NULL DEFAULT 0,
  libraryId TEXT,
  isExternal INTEGER NOT NULL DEFAULT 0,
  deletedAt TEXT,
  localDateTime TEXT NOT NULL,
  stackId TEXT,
  duplicateId TEXT,
  status TEXT NOT NULL DEFAULT 'active',
  updateId TEXT NOT NULL,
  visibility TEXT NOT NULL DEFAULT 'timeline',
  width INTEGER,
  height INTEGER,
  isEdited INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS asset_owner_checksum_uq ON asset(ownerId, checksum) WHERE libraryId IS NULL;

CREATE TABLE IF NOT EXISTS asset_file (
  id TEXT PRIMARY KEY,
  assetId TEXT NOT NULL REFERENCES asset(id) ON DELETE CASCADE,
  createdAt TEXT NOT NULL,
  updatedAt TEXT NOT NULL,
  type TEXT NOT NULL,
  path TEXT NOT NULL,
  updateId TEXT NOT NULL,
  isEdited INTEGER NOT NULL DEFAULT 0,
  isProgressive INTEGER NOT NULL DEFAULT 0,
  isTransparent INTEGER NOT NULL DEFAULT 0,
  UNIQUE(assetId, type, isEdited)
);

CREATE TABLE IF NOT EXISTS shared_link (
  id TEXT PRIMARY KEY,
  description TEXT,
  userId TEXT NOT NULL REFERENCES user(id) ON DELETE CASCADE,
  key TEXT NOT NULL UNIQUE,
  type TEXT NOT NULL,
  createdAt TEXT NOT NULL,
  expiresAt TEXT,
  allowUpload INTEGER NOT NULL DEFAULT 0,
  albumId TEXT REFERENCES album(id) ON DELETE CASCADE,
  allowDownload INTEGER NOT NULL DEFAULT 1,
  showExif INTEGER NOT NULL DEFAULT 1,
  password TEXT,
  slug TEXT UNIQUE
);

CREATE TABLE IF NOT EXISTS shared_link_asset (
  assetId TEXT NOT NULL REFERENCES asset(id) ON DELETE CASCADE,
  sharedLinkId TEXT NOT NULL REFERENCES shared_link(id) ON DELETE CASCADE,
  PRIMARY KEY (assetId, sharedLinkId)
);

CREATE TABLE IF NOT EXISTS asset_keyframe (
  assetId TEXT PRIMARY KEY REFERENCES asset(id) ON DELETE CASCADE,
  pts TEXT NOT NULL,
  accDuration TEXT NOT NULL,
  ownDuration TEXT NOT NULL,
  totalDuration INTEGER NOT NULL,
  packetCount INTEGER NOT NULL,
  outputFrames INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS asset_metadata (
  assetId TEXT NOT NULL REFERENCES asset(id) ON DELETE CASCADE,
  key TEXT NOT NULL,
  value TEXT NOT NULL,
  updateId TEXT NOT NULL,
  updatedAt TEXT NOT NULL,
  PRIMARY KEY (assetId, key)
);

CREATE TABLE IF NOT EXISTS asset_face (
  id TEXT PRIMARY KEY,
  assetId TEXT NOT NULL REFERENCES asset(id) ON DELETE CASCADE,
  personGroupId TEXT,
  imageWidth INTEGER NOT NULL DEFAULT 0,
  imageHeight INTEGER NOT NULL DEFAULT 0,
  boundingBoxX1 INTEGER NOT NULL DEFAULT 0,
  boundingBoxY1 INTEGER NOT NULL DEFAULT 0,
  boundingBoxX2 INTEGER NOT NULL DEFAULT 0,
  boundingBoxY2 INTEGER NOT NULL DEFAULT 0,
  sourceType TEXT NOT NULL DEFAULT 'machine-learning',
  deletedAt TEXT,
  updatedAt TEXT NOT NULL,
  updateId TEXT NOT NULL,
  isVisible INTEGER NOT NULL DEFAULT 1,
  ownerId TEXT NOT NULL,
  assetVisibility TEXT NOT NULL DEFAULT 'timeline',
  assetDeletedAt TEXT
);

CREATE TABLE IF NOT EXISTS person_group (
  id TEXT PRIMARY KEY,
  clusterGroupId TEXT NOT NULL REFERENCES cluster_group(id) ON DELETE CASCADE,
  createdAt TEXT NOT NULL,
  createId TEXT NOT NULL,
  updatedAt TEXT NOT NULL,
  updateId TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS person (
  ownerId TEXT NOT NULL REFERENCES user(id) ON DELETE CASCADE,
  personGroupId TEXT NOT NULL REFERENCES person_group(id) ON DELETE CASCADE,
  createdAt TEXT NOT NULL,
  updatedAt TEXT NOT NULL,
  name TEXT NOT NULL DEFAULT '',
  thumbnailPath TEXT NOT NULL DEFAULT '',
  isHidden INTEGER NOT NULL DEFAULT 0,
  birthDate TEXT,
  faceAssetId TEXT,
  isFavorite INTEGER NOT NULL DEFAULT 0,
  color TEXT,
  updateId TEXT NOT NULL,
  PRIMARY KEY (ownerId, personGroupId)
);

CREATE TABLE IF NOT EXISTS album (
  id TEXT PRIMARY KEY,
  albumName TEXT NOT NULL DEFAULT 'Untitled Album',
  createdAt TEXT NOT NULL,
  albumThumbnailAssetId TEXT REFERENCES asset(id) ON DELETE SET NULL,
  updatedAt TEXT NOT NULL,
  description TEXT,
  deletedAt TEXT,
  isActivityEnabled INTEGER NOT NULL DEFAULT 1,
  isPinned INTEGER NOT NULL DEFAULT 0,
  "order" TEXT NOT NULL DEFAULT 'desc',
  updateId TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS album_asset (
  albumId TEXT NOT NULL REFERENCES album(id) ON DELETE CASCADE,
  assetId TEXT NOT NULL REFERENCES asset(id) ON DELETE CASCADE,
  createdAt TEXT NOT NULL,
  updatedAt TEXT NOT NULL,
  updateId TEXT NOT NULL,
  PRIMARY KEY (albumId, assetId)
);

CREATE TABLE IF NOT EXISTS album_user (
  albumId TEXT NOT NULL REFERENCES album(id) ON DELETE CASCADE,
  userId TEXT NOT NULL REFERENCES user(id) ON DELETE CASCADE,
  role TEXT NOT NULL DEFAULT 'editor',
  createId TEXT NOT NULL,
  createdAt TEXT NOT NULL,
  updateId TEXT NOT NULL,
  updatedAt TEXT NOT NULL,
  PRIMARY KEY (albumId, userId)
);

CREATE TABLE IF NOT EXISTS tag (
  id TEXT PRIMARY KEY,
  userId TEXT NOT NULL REFERENCES user(id) ON DELETE CASCADE,
  value TEXT NOT NULL,
  createdAt TEXT NOT NULL,
  updatedAt TEXT NOT NULL,
  color TEXT,
  parentId TEXT REFERENCES tag(id) ON DELETE CASCADE,
  updateId TEXT NOT NULL,
  UNIQUE(userId, value)
);

CREATE TABLE IF NOT EXISTS tag_asset (
  assetId TEXT NOT NULL REFERENCES asset(id) ON DELETE CASCADE,
  tagId TEXT NOT NULL REFERENCES tag(id) ON DELETE CASCADE,
  PRIMARY KEY (assetId, tagId)
);

CREATE TABLE IF NOT EXISTS tag_closure (
  id_ancestor TEXT NOT NULL REFERENCES tag(id) ON DELETE CASCADE,
  id_descendant TEXT NOT NULL REFERENCES tag(id) ON DELETE CASCADE,
  PRIMARY KEY (id_ancestor, id_descendant)
);

CREATE TABLE IF NOT EXISTS stack (
  id TEXT PRIMARY KEY,
  createdAt TEXT NOT NULL,
  updatedAt TEXT NOT NULL,
  updateId TEXT NOT NULL,
  primaryAssetId TEXT NOT NULL UNIQUE REFERENCES asset(id) ON DELETE CASCADE,
  ownerId TEXT NOT NULL REFERENCES user(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS partner (
  sharedById TEXT NOT NULL REFERENCES user(id) ON DELETE CASCADE,
  sharedWithId TEXT NOT NULL REFERENCES user(id) ON DELETE CASCADE,
  createdAt TEXT NOT NULL,
  createId TEXT NOT NULL,
  updatedAt TEXT NOT NULL,
  inTimeline INTEGER NOT NULL DEFAULT 0,
  updateId TEXT NOT NULL,
  PRIMARY KEY (sharedById, sharedWithId)
);

CREATE TABLE IF NOT EXISTS library (
  id TEXT PRIMARY KEY,
  ownerId TEXT NOT NULL REFERENCES user(id) ON DELETE CASCADE,
  name TEXT NOT NULL,
  createdAt TEXT NOT NULL,
  updatedAt TEXT NOT NULL,
  refreshedAt TEXT,
  importPaths TEXT NOT NULL DEFAULT '[]',
  exclusionPatterns TEXT NOT NULL DEFAULT '[]',
  updateId TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS job_queue (
  id TEXT PRIMARY KEY,
  queue TEXT NOT NULL,
  name TEXT NOT NULL,
  data TEXT,
  status TEXT NOT NULL DEFAULT 'waiting',
  attempts INTEGER NOT NULL DEFAULT 0,
  error TEXT,
  createdAt TEXT NOT NULL,
  updatedAt TEXT NOT NULL,
  startedAt TEXT,
  completedAt TEXT
);
CREATE INDEX IF NOT EXISTS job_queue_queue_status_idx ON job_queue(queue, status, createdAt);
CREATE TABLE IF NOT EXISTS job_queue_state (
  name TEXT PRIMARY KEY,
  paused INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS asset_job_status (
  assetId TEXT PRIMARY KEY REFERENCES asset(id) ON DELETE CASCADE,
  metadataExtractedAt TEXT,
  thumbnailsGeneratedAt TEXT,
  facesRecognizedAt TEXT,
  duplicatesDetectedAt TEXT,
  ocrAt TEXT
);

CREATE TABLE IF NOT EXISTS integrity_report (
  id TEXT PRIMARY KEY,
  type TEXT NOT NULL,
  path TEXT NOT NULL,
  createdAt TEXT NOT NULL,
  assetId TEXT REFERENCES asset(id) ON DELETE CASCADE,
  fileAssetId TEXT REFERENCES asset_file(id) ON DELETE CASCADE,
  UNIQUE(type, path)
);

CREATE TABLE IF NOT EXISTS face_search (
  faceId TEXT PRIMARY KEY REFERENCES asset_face(id) ON DELETE CASCADE,
  embedding BLOB NOT NULL
);

CREATE TABLE IF NOT EXISTS smart_search (
  assetId TEXT PRIMARY KEY REFERENCES asset(id) ON DELETE CASCADE,
  embedding BLOB NOT NULL
);

CREATE TABLE IF NOT EXISTS vector_index_state (
  kind TEXT PRIMARY KEY,
  generation INTEGER NOT NULL DEFAULT 0,
  updatedAt TEXT NOT NULL,
  entryCount INTEGER NOT NULL DEFAULT 0,
  builtGeneration INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS asset_upload (
  id TEXT PRIMARY KEY,
  ownerId TEXT NOT NULL REFERENCES user(id) ON DELETE CASCADE,
  sharedLinkId TEXT REFERENCES shared_link(id) ON DELETE SET NULL,
  originalFileName TEXT NOT NULL,
  fileCreatedAt TEXT NOT NULL,
  fileModifiedAt TEXT NOT NULL,
  isFavorite INTEGER NOT NULL DEFAULT 0,
  visibility TEXT NOT NULL DEFAULT 'timeline',
  livePhotoVideoId TEXT,
  iCloudId TEXT,
  checksum BLOB NOT NULL,
  path TEXT NOT NULL,
  size INTEGER NOT NULL,
  sidecarPath TEXT,
  createdAt TEXT NOT NULL,
  updatedAt TEXT NOT NULL,
  updateId TEXT NOT NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS asset_upload_owner_checksum_uq ON asset_upload(ownerId, checksum);

CREATE TABLE IF NOT EXISTS asset_exif (
  assetId TEXT PRIMARY KEY REFERENCES asset(id) ON DELETE CASCADE,
  make TEXT,
  model TEXT,
  exifImageWidth INTEGER,
  exifImageHeight INTEGER,
  fileSizeInByte INTEGER,
  orientation TEXT,
  dateTimeOriginal TEXT,
  modifyDate TEXT,
  lensModel TEXT,
  fNumber REAL,
  focalLength REAL,
  iso INTEGER,
  latitude REAL,
  longitude REAL,
  city TEXT,
  state TEXT,
  country TEXT,
  description TEXT NOT NULL DEFAULT '',
  fps REAL,
  exposureTime TEXT,
  livePhotoCID TEXT,
  timeZone TEXT,
  projectionType TEXT,
  profileDescription TEXT,
  colorspace TEXT,
  bitsPerSample INTEGER,
  autoStackId TEXT,
  rating INTEGER,
  tags TEXT,
  updatedAt TEXT NOT NULL,
  updateId TEXT NOT NULL,
  lockedProperties TEXT
);

CREATE TABLE IF NOT EXISTS asset_text_index (
  assetId TEXT PRIMARY KEY REFERENCES asset(id) ON DELETE CASCADE,
  filename TEXT NOT NULL,
  description TEXT NOT NULL DEFAULT ''
);

CREATE TABLE IF NOT EXISTS asset_text_trigram (
  assetId TEXT NOT NULL REFERENCES asset(id) ON DELETE CASCADE,
  field TEXT NOT NULL,
  token TEXT NOT NULL,
  PRIMARY KEY (assetId, field, token)
);
CREATE INDEX IF NOT EXISTS asset_text_trigram_lookup ON asset_text_trigram(field, token, assetId);

CREATE TABLE IF NOT EXISTS person_text_index (
  ownerId TEXT NOT NULL,
  personGroupId TEXT NOT NULL,
  name TEXT NOT NULL,
  PRIMARY KEY (ownerId, personGroupId),
  FOREIGN KEY (ownerId, personGroupId) REFERENCES person(ownerId, personGroupId) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS person_text_trigram (
  ownerId TEXT NOT NULL,
  personGroupId TEXT NOT NULL,
  token TEXT NOT NULL,
  PRIMARY KEY (ownerId, personGroupId, token),
  FOREIGN KEY (ownerId, personGroupId) REFERENCES person(ownerId, personGroupId) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS person_text_trigram_lookup ON person_text_trigram(ownerId, token, personGroupId);

CREATE INDEX IF NOT EXISTS asset_exif_city_idx ON asset_exif(city);
CREATE INDEX IF NOT EXISTS asset_exif_state_idx ON asset_exif(state);
CREATE INDEX IF NOT EXISTS asset_exif_country_idx ON asset_exif(country);
